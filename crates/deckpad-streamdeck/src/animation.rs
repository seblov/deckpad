//! Animated GIF decoding, pre-encoded frame caching, and non-blocking key frame ticker.
//!
//! Decodes multi-frame GIFs with proper canvas compositing and disposal handling,
//! resizes frames to the target Stream Deck key size, pre-encodes each frame to the
//! device's native format (BMP/JPEG) and HID report packets, and schedules frame
//! uploads without blocking.

use crate::StreamDeckError;
use crate::codec::encode_for_device;
use crate::device::DeviceDescriptor;
use crate::hid_protocol::build_key_image_reports;
use crate::manager::DeckManager;
use crate::renderer::RgbaImage;
use gif::{ColorOutput, DecodeOptions, DisposalMethod};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::Path;
use std::time::{Duration, Instant};

/// Standard fallback delay when a GIF frame specifies a delay of `0`.
pub const DEFAULT_ZERO_DELAY: Duration = Duration::from_millis(100);
/// Minimum per-frame delay enforced to avoid saturating USB HID bandwidth (50 FPS cap).
pub const MIN_FRAME_DELAY: Duration = Duration::from_millis(20);

/// One composited RGBA frame decoded from a GIF animation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedGifFrame {
    pub image: RgbaImage,
    pub delay: Duration,
}

/// Complete decoded GIF animation with logical screen dimensions and composited frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedGif {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<DecodedGifFrame>,
}

/// Decode an animated (or single-frame) GIF from an in-memory byte slice.
pub fn decode_gif_bytes(bytes: &[u8]) -> Result<DecodedGif, StreamDeckError> {
    decode_gif_reader(Cursor::new(bytes))
}

/// Decode an animated (or single-frame) GIF from a file on disk.
pub fn decode_gif_file(path: impl AsRef<Path>) -> Result<DecodedGif, StreamDeckError> {
    let file = File::open(path.as_ref()).map_err(|err| {
        StreamDeckError::ImageEncoding(format!(
            "failed to open GIF '{}': {err}",
            path.as_ref().display()
        ))
    })?;
    decode_gif_reader(BufReader::new(file))
}

fn normalize_frame_delay(delay_centiseconds: u16) -> Duration {
    if delay_centiseconds == 0 {
        DEFAULT_ZERO_DELAY
    } else {
        Duration::from_millis(u64::from(delay_centiseconds) * 10).max(MIN_FRAME_DELAY)
    }
}

fn decode_gif_reader<R: Read>(reader: R) -> Result<DecodedGif, StreamDeckError> {
    let mut opts = DecodeOptions::new();
    opts.set_color_output(ColorOutput::RGBA);

    let mut decoder = opts
        .read_info(reader)
        .map_err(|err| StreamDeckError::ImageEncoding(format!("GIF decode error: {err}")))?;

    let screen_w = u32::from(decoder.width());
    let screen_h = u32::from(decoder.height());
    if screen_w == 0 || screen_h == 0 {
        return Err(StreamDeckError::ImageEncoding(
            "GIF logical screen dimensions must be non-zero".into(),
        ));
    }

    let mut canvas = RgbaImage::new(screen_w, screen_h, [0, 0, 0, 0]);
    let mut frames = Vec::new();

    while let Some(frame) = decoder
        .read_next_frame()
        .map_err(|err| StreamDeckError::ImageEncoding(format!("GIF frame decode error: {err}")))?
    {
        let left = u32::from(frame.left);
        let top = u32::from(frame.top);
        let fw = u32::from(frame.width);
        let fh = u32::from(frame.height);
        let disposal = frame.dispose;
        let delay = normalize_frame_delay(frame.delay);

        let previous_canvas = if disposal == DisposalMethod::Previous {
            Some(canvas.clone())
        } else {
            None
        };

        // Composite frame buffer onto the logical screen canvas.
        let buf = frame.buffer.as_ref();
        for fy in 0..fh {
            let cy = top + fy;
            if cy >= screen_h {
                continue;
            }
            for fx in 0..fw {
                let cx = left + fx;
                if cx >= screen_w {
                    continue;
                }
                let src_idx = (fy as usize * fw as usize + fx as usize) * 4;
                let Some(px) = buf.get(src_idx..src_idx + 4) else {
                    continue;
                };
                if px[3] != 0 {
                    canvas.set_pixel(cx as i32, cy as i32, [px[0], px[1], px[2], px[3]]);
                }
            }
        }

        frames.push(DecodedGifFrame {
            image: canvas.clone(),
            delay,
        });

        match disposal {
            DisposalMethod::Background => {
                for fy in 0..fh {
                    let cy = top + fy;
                    if cy >= screen_h {
                        continue;
                    }
                    for fx in 0..fw {
                        let cx = left + fx;
                        if cx >= screen_w {
                            continue;
                        }
                        canvas.set_pixel(cx as i32, cy as i32, [0, 0, 0, 0]);
                    }
                }
            }
            DisposalMethod::Previous => {
                if let Some(prev) = previous_canvas {
                    canvas = prev;
                }
            }
            DisposalMethod::Keep | DisposalMethod::Any => {}
        }
    }

    if frames.is_empty() {
        return Err(StreamDeckError::ImageEncoding(
            "GIF contains no image frames".into(),
        ));
    }

    Ok(DecodedGif {
        width: screen_w,
        height: screen_h,
        frames,
    })
}

/// One pre-encoded, device-formatted animation frame ready for immediate HID upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedAnimationFrame {
    pub delay: Duration,
    /// Pre-encoded BMP/JPEG bytes in the target device's orientation.
    pub encoded_image: Vec<u8>,
    /// Pre-framed HID output reports ready to transmit on each tick.
    pub hid_reports: Vec<Vec<u8>>,
}

/// Pre-encoded animation bound to a specific `(deck_id, key_index)` slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedKeyAnimation {
    pub deck_id: String,
    pub key_index: u8,
    pub frames: Vec<EncodedAnimationFrame>,
}

impl PreparedKeyAnimation {
    /// Resize, encode, and frame every decoded GIF frame for `descriptor` and `key_index`.
    pub fn from_gif(
        deck_id: impl Into<String>,
        key_index: u8,
        descriptor: &DeviceDescriptor,
        gif: &DecodedGif,
    ) -> Result<Self, StreamDeckError> {
        let Some((key_w, key_h)) = descriptor
            .key_size
            .filter(|_| descriptor.image_format.is_some())
        else {
            return Err(StreamDeckError::UnsupportedDevice(
                descriptor.name.to_string(),
            ));
        };
        let key_count = descriptor.kind.key_count();
        if usize::from(key_index) >= key_count {
            return Err(StreamDeckError::KeyOutOfRange {
                key_index: usize::from(key_index),
                key_count,
            });
        }
        if gif.frames.is_empty() {
            return Err(StreamDeckError::ImageEncoding(
                "cannot prepare animation with zero frames".into(),
            ));
        }

        let mut frames = Vec::with_capacity(gif.frames.len());
        for frame in &gif.frames {
            let resized = frame
                .image
                .resize_bilinear(u32::from(key_w), u32::from(key_h));
            let encoded_image = encode_for_device(&resized, descriptor)?;
            let hid_reports = build_key_image_reports(descriptor, key_index, &encoded_image)?;
            frames.push(EncodedAnimationFrame {
                delay: frame.delay,
                encoded_image,
                hid_reports,
            });
        }

        Ok(Self {
            deck_id: deck_id.into(),
            key_index,
            frames,
        })
    }

    /// Convenience helper to decode GIF bytes and pre-encode them for a target device key.
    pub fn from_gif_bytes(
        deck_id: impl Into<String>,
        key_index: u8,
        descriptor: &DeviceDescriptor,
        bytes: &[u8],
    ) -> Result<Self, StreamDeckError> {
        let gif = decode_gif_bytes(bytes)?;
        Self::from_gif(deck_id, key_index, descriptor, &gif)
    }

    /// Convenience helper to decode a GIF file and pre-encode it for a target device key.
    pub fn from_gif_file(
        deck_id: impl Into<String>,
        key_index: u8,
        descriptor: &DeviceDescriptor,
        path: impl AsRef<Path>,
    ) -> Result<Self, StreamDeckError> {
        let gif = decode_gif_file(path)?;
        Self::from_gif(deck_id, key_index, descriptor, &gif)
    }
}

/// Update emitted by [`AnimatedKeyTicker::tick`] when a key's next frame is due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimationFrameUpdate {
    pub deck_id: String,
    pub key_index: u8,
    pub frame_index: usize,
    pub hid_reports: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct ScheduledKey {
    animation: PreparedKeyAnimation,
    /// Index of the next frame to emit when `next_frame_at` is reached.
    next_frame_index: usize,
    /// Index of the most recently emitted frame (if any).
    last_emitted_index: Option<usize>,
    next_frame_at: Instant,
}

/// Non-blocking scheduler for animated Stream Deck keys.
///
/// Tracks per-key frame timers using pre-encoded HID report caches so ticking
/// never blocks on decoding or JPEG/BMP encoding.
#[derive(Debug, Default)]
pub struct AnimatedKeyTicker {
    slots: BTreeMap<(String, u8), ScheduledKey>,
}

impl AnimatedKeyTicker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register (or replace) an animated key; frame 0 becomes immediately due at `now`.
    pub fn register(&mut self, animation: PreparedKeyAnimation, now: Instant) {
        if animation.frames.is_empty() {
            return;
        }
        let slot_key = (animation.deck_id.clone(), animation.key_index);
        self.slots.insert(
            slot_key,
            ScheduledKey {
                animation,
                next_frame_index: 0,
                last_emitted_index: None,
                next_frame_at: now,
            },
        );
    }

    /// Remove an animated key from the ticker.
    pub fn unregister(&mut self, deck_id: &str, key_index: u8) -> bool {
        self.slots
            .remove(&(deck_id.to_string(), key_index))
            .is_some()
    }

    /// Remove all animated keys belonging to `deck_id` (e.g. on page switch or disconnect).
    pub fn clear_deck(&mut self, deck_id: &str) {
        self.slots.retain(|(id, _), _| id != deck_id);
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Index of the frame most recently emitted for `(deck_id, key_index)`.
    pub fn current_frame_index(&self, deck_id: &str, key_index: u8) -> Option<usize> {
        self.slots
            .get(&(deck_id.to_string(), key_index))
            .and_then(|slot| slot.last_emitted_index)
    }

    /// How long until the earliest scheduled frame across all registered keys is due.
    /// Returns `None` when no animated keys are registered.
    pub fn time_until_next_frame(&self, now: Instant) -> Option<Duration> {
        self.slots
            .values()
            .map(|slot| slot.next_frame_at.saturating_duration_since(now))
            .min()
    }

    /// Non-blocking tick: returns pre-encoded frame updates for all keys due at `now`.
    pub fn tick(&mut self, now: Instant) -> Vec<AnimationFrameUpdate> {
        let mut updates = Vec::new();
        for slot in self.slots.values_mut() {
            if now < slot.next_frame_at {
                continue;
            }
            let frame_count = slot.animation.frames.len();
            let frame_index = slot.next_frame_index % frame_count;
            let frame = &slot.animation.frames[frame_index];
            updates.push(AnimationFrameUpdate {
                deck_id: slot.animation.deck_id.clone(),
                key_index: slot.animation.key_index,
                frame_index,
                hid_reports: frame.hid_reports.clone(),
            });
            slot.last_emitted_index = Some(frame_index);
            slot.next_frame_index = (frame_index + 1) % frame_count;
            // Anchor next deadline to `now` so a paused loop never causes burst catch-up.
            slot.next_frame_at = now + frame.delay;
        }
        updates
    }

    /// Non-blocking tick that immediately writes due HID reports to `manager`.
    /// Returns the number of keys updated.
    pub fn tick_and_upload(
        &mut self,
        manager: &mut DeckManager,
        now: Instant,
    ) -> Result<usize, StreamDeckError> {
        let updates = self.tick(now);
        let count = updates.len();
        for update in updates {
            for report in &update.hid_reports {
                manager.write_report(&update.deck_id, report)?;
            }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::ConnectedDeck;
    use crate::transport::MemoryTransport;
    use deckpad_core::deck::{DeckDeviceKind, DeckPage, DeckProfile};
    use std::collections::BTreeMap as StdBTreeMap;
    use uuid::Uuid;

    /// Build a valid multi-frame GIF in memory using the `gif` encoder.
    fn make_test_gif(
        width: u16,
        height: u16,
        frames: &[([u8; 3], u16, DisposalMethod)],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut out, width, height, &[]).unwrap();
            encoder.set_repeat(gif::Repeat::Infinite).unwrap();
            for &(rgb, delay_cs, disposal) in frames {
                let mut rgba = Vec::with_capacity(usize::from(width) * usize::from(height) * 4);
                for _ in 0..(usize::from(width) * usize::from(height)) {
                    rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
                let mut frame = gif::Frame::from_rgba(width, height, &mut rgba);
                frame.delay = delay_cs;
                frame.dispose = disposal;
                encoder.write_frame(&frame).unwrap();
            }
        }
        out
    }

    #[test]
    fn decodes_multiframe_gif_with_delays_and_colors() {
        let bytes = make_test_gif(
            4,
            4,
            &[
                ([255, 0, 0], 5, DisposalMethod::Keep),   // 50 ms
                ([0, 255, 0], 12, DisposalMethod::Keep),  // 120 ms
                ([0, 0, 255], 0, DisposalMethod::Keep),   // 0 -> DEFAULT_ZERO_DELAY (100 ms)
                ([255, 255, 0], 1, DisposalMethod::Keep), // 10 ms -> clamped to MIN_FRAME_DELAY (20 ms)
            ],
        );

        let decoded = decode_gif_bytes(&bytes).unwrap();
        assert_eq!((decoded.width, decoded.height), (4, 4));
        assert_eq!(decoded.frames.len(), 4);
        assert_eq!(decoded.frames[0].delay, Duration::from_millis(50));
        assert_eq!(decoded.frames[1].delay, Duration::from_millis(120));
        assert_eq!(decoded.frames[2].delay, DEFAULT_ZERO_DELAY);
        assert_eq!(decoded.frames[3].delay, MIN_FRAME_DELAY);

        assert_eq!(decoded.frames[0].image.pixel(0, 0), Some([255, 0, 0, 255]));
        assert_eq!(decoded.frames[1].image.pixel(2, 2), Some([0, 255, 0, 255]));
        assert_eq!(decoded.frames[2].image.pixel(3, 3), Some([0, 0, 255, 255]));
        assert_eq!(
            decoded.frames[3].image.pixel(1, 1),
            Some([255, 255, 0, 255])
        );
    }

    #[test]
    fn rejects_invalid_gif_bytes() {
        assert!(matches!(
            decode_gif_bytes(b"not a gif"),
            Err(StreamDeckError::ImageEncoding(_))
        ));
    }

    #[test]
    fn prepares_preencoded_frames_for_jpeg_and_bmp_devices() {
        let bytes = make_test_gif(
            8,
            8,
            &[
                ([255, 0, 0], 6, DisposalMethod::Keep),
                ([0, 0, 255], 8, DisposalMethod::Keep),
            ],
        );

        let mk2 = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoMk2).unwrap();
        let prep_mk2 = PreparedKeyAnimation::from_gif_bytes("sd-mk2", 0, mk2, &bytes).unwrap();
        assert_eq!(prep_mk2.frames.len(), 2);
        assert_eq!(prep_mk2.frames[0].delay, Duration::from_millis(60));
        assert_eq!(&prep_mk2.frames[0].encoded_image[..2], &[0xFF, 0xD8]);
        assert!(!prep_mk2.frames[0].hid_reports.is_empty());
        assert_eq!(&prep_mk2.frames[0].hid_reports[0][..2], &[0x02, 0x07]);

        let mini = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoMini).unwrap();
        let prep_mini = PreparedKeyAnimation::from_gif_bytes("sd-mini", 1, mini, &bytes).unwrap();
        assert_eq!(&prep_mini.frames[0].encoded_image[..2], b"BM");
        assert_eq!(&prep_mini.frames[0].hid_reports[0][..2], &[0x02, 0x01]);

        let pedal = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoPedal).unwrap();
        assert!(matches!(
            PreparedKeyAnimation::from_gif_bytes("sd-pedal", 0, pedal, &bytes),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
        assert!(matches!(
            PreparedKeyAnimation::from_gif_bytes("sd-mk2", 99, mk2, &bytes),
            Err(StreamDeckError::KeyOutOfRange { .. })
        ));
    }

    #[test]
    fn ticker_schedules_frames_without_blocking_and_uploads_to_manager() {
        let bytes = make_test_gif(
            4,
            4,
            &[
                ([255, 0, 0], 5, DisposalMethod::Keep),  // 50 ms
                ([0, 255, 0], 10, DisposalMethod::Keep), // 100 ms
            ],
        );
        let mk2 = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoMk2).unwrap();
        let anim = PreparedKeyAnimation::from_gif_bytes("sd-1", 2, mk2, &bytes).unwrap();

        let mut ticker = AnimatedKeyTicker::new();
        let t0 = Instant::now();
        assert!(ticker.is_empty());
        assert_eq!(ticker.time_until_next_frame(t0), None);

        ticker.register(anim, t0);
        assert_eq!(ticker.len(), 1);
        assert_eq!(ticker.time_until_next_frame(t0), Some(Duration::ZERO));

        // Frame 0 is emitted immediately at t0.
        let u0 = ticker.tick(t0);
        assert_eq!(u0.len(), 1);
        assert_eq!(u0[0].frame_index, 0);
        assert_eq!(ticker.current_frame_index("sd-1", 2), Some(0));

        // Before 50 ms elapses, no frame is due.
        let t_mid = t0 + Duration::from_millis(30);
        assert!(ticker.tick(t_mid).is_empty());
        assert_eq!(
            ticker.time_until_next_frame(t_mid),
            Some(Duration::from_millis(20))
        );

        // At t0 + 50 ms, frame 1 is due.
        let t1 = t0 + Duration::from_millis(50);
        let u1 = ticker.tick(t1);
        assert_eq!(u1.len(), 1);
        assert_eq!(u1[0].frame_index, 1);
        assert_eq!(ticker.current_frame_index("sd-1", 2), Some(1));

        // At t1 + 100 ms, wraps back to frame 0 and uploads through DeckManager.
        let mut mgr = DeckManager::new();
        let transport = MemoryTransport::new();
        let probe = transport.clone();
        mgr.connect_deck(
            ConnectedDeck {
                id: "sd-1".into(),
                serial: None,
                kind: DeckDeviceKind::ElgatoMk2,
                active_page: 0,
            },
            Box::new(transport),
            DeckProfile {
                id: Uuid::new_v4(),
                name: "Test".into(),
                device_kind: DeckDeviceKind::ElgatoMk2,
                pages: vec![DeckPage {
                    id: Uuid::new_v4(),
                    name: "Main".into(),
                    keys: StdBTreeMap::new(), dials: Default::default()
                }],
            },
        )
        .unwrap();

        let t2 = t1 + Duration::from_millis(100);
        let uploaded = ticker.tick_and_upload(&mut mgr, t2).unwrap();
        assert_eq!(uploaded, 1);
        assert_eq!(ticker.current_frame_index("sd-1", 2), Some(0));
        assert!(!probe.written_reports().is_empty());
        assert_eq!(probe.written_reports()[0][2], 2); // key_index 2

        ticker.clear_deck("sd-1");
        assert!(ticker.is_empty());
    }
}
