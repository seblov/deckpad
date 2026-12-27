//! Elgato Stream Deck HID report framing.
//!
//! Three wire protocols are used across the hardware families:
//! - Original (v1): 8191-byte `0x02 0x01` image reports, 16-byte header,
//!   1-based page numbers, 1-based horizontally mirrored key indices.
//! - Mini family (v1): 1024-byte `0x02 0x01` image reports, 16-byte header,
//!   0-based page numbers, 1-based key indices.
//! - MK.2 / XL / Plus / Neo / Pedal (v2): 1024-byte `0x02 0x07` image reports,
//!   8-byte header with little-endian chunk length and page index.

use crate::StreamDeckError;
use crate::actions::DeckInput;
use crate::device::DeviceDescriptor;
use deckpad_core::deck::DeckDeviceKind;

const ORIGINAL_IMAGE_REPORT_LEN: usize = 8191;
const MINI_IMAGE_REPORT_LEN: usize = 1024;
const V1_IMAGE_HEADER_LEN: usize = 16;
const V2_IMAGE_REPORT_LEN: usize = 1024;
const V2_IMAGE_HEADER_LEN: usize = 8;
const PLUS_TOUCHSTRIP_REPORT_LEN: usize = 1024;
const PLUS_TOUCHSTRIP_HEADER_LEN: usize = 16;
const V1_FEATURE_REPORT_LEN: usize = 17;
const V2_FEATURE_REPORT_LEN: usize = 32;

/// Stream Deck+ touchstrip dimensions in pixels.
pub const PLUS_TOUCHSTRIP_WIDTH: u16 = 800;
pub const PLUS_TOUCHSTRIP_HEIGHT: u16 = 100;
/// Number of equal dial segments across the Stream Deck+ touchstrip.
pub const PLUS_TOUCHSTRIP_SEGMENTS: u8 = 4;
/// Width of one dial segment on the Stream Deck+ touchstrip (`800 / 4`).
pub const PLUS_TOUCHSTRIP_SEGMENT_WIDTH: u16 = 200;

/// Stream Deck Neo infobar dimensions in pixels.
pub const NEO_INFOBAR_WIDTH: u16 = 248;
pub const NEO_INFOBAR_HEIGHT: u16 = 58;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Original,
    Mini,
    V2,
}

fn protocol(descriptor: &DeviceDescriptor) -> Protocol {
    match descriptor.kind {
        DeckDeviceKind::ElgatoOriginal => Protocol::Original,
        DeckDeviceKind::ElgatoMini => Protocol::Mini,
        _ => Protocol::V2,
    }
}

/// Map a logical key index to the key index the device firmware uses.
/// Original decks report and accept keys in mirrored column order.
fn wire_key_index(descriptor: &DeviceDescriptor, key_index: u8) -> u8 {
    if protocol(descriptor) != Protocol::Original {
        return key_index;
    }
    let cols = descriptor.kind.grid_size().1;
    let col = key_index % cols;
    (key_index - col) + ((cols - 1) - col)
}

/// Split and frame an encoded key image into HID output reports.
pub fn build_key_image_reports(
    descriptor: &DeviceDescriptor,
    key_index: u8,
    encoded_image: &[u8],
) -> Result<Vec<Vec<u8>>, StreamDeckError> {
    if descriptor.image_format.is_none() || descriptor.key_size.is_none() {
        return Err(StreamDeckError::UnsupportedDevice(
            descriptor.name.to_string(),
        ));
    }
    let key_count = descriptor.kind.key_count();
    if usize::from(key_index) >= key_count {
        return Err(StreamDeckError::KeyOutOfRange {
            key_index: usize::from(key_index),
            key_count,
        });
    }

    let protocol = protocol(descriptor);
    let (report_len, header_len) = match protocol {
        Protocol::Original => (ORIGINAL_IMAGE_REPORT_LEN, V1_IMAGE_HEADER_LEN),
        Protocol::Mini => (MINI_IMAGE_REPORT_LEN, V1_IMAGE_HEADER_LEN),
        Protocol::V2 => (V2_IMAGE_REPORT_LEN, V2_IMAGE_HEADER_LEN),
    };
    let payload_len = report_len - header_len;
    let page_count = encoded_image.len().div_ceil(payload_len);
    let mut reports = Vec::with_capacity(page_count);

    for (page, chunk) in encoded_image.chunks(payload_len).enumerate() {
        let is_last = page + 1 == page_count;
        let mut report = vec![0u8; report_len];
        match protocol {
            Protocol::Original => {
                report[0] = 0x02;
                report[1] = 0x01;
                report[2] = (page + 1) as u8;
                report[4] = u8::from(is_last);
                report[5] = wire_key_index(descriptor, key_index) + 1;
            }
            Protocol::Mini => {
                report[0] = 0x02;
                report[1] = 0x01;
                report[2] = page as u8;
                report[4] = u8::from(is_last);
                report[5] = key_index + 1;
            }
            Protocol::V2 => {
                report[0] = 0x02;
                report[1] = 0x07;
                report[2] = key_index;
                report[3] = u8::from(is_last);
                report[4..6].copy_from_slice(&(chunk.len() as u16).to_le_bytes());
                report[6..8].copy_from_slice(&(page as u16).to_le_bytes());
            }
        }
        report[header_len..header_len + chunk.len()].copy_from_slice(chunk);
        reports.push(report);
    }

    Ok(reports)
}

/// Build the global brightness feature report (percent is clamped to `0..=100`).
pub fn build_brightness_report(descriptor: &DeviceDescriptor, percent: u8) -> Vec<u8> {
    let percent = percent.min(100);
    match protocol(descriptor) {
        Protocol::Original | Protocol::Mini => {
            let mut report = vec![0u8; V1_FEATURE_REPORT_LEN];
            report[..6].copy_from_slice(&[0x05, 0x55, 0xAA, 0xD1, 0x01, percent]);
            report
        }
        Protocol::V2 => {
            let mut report = vec![0u8; V2_FEATURE_REPORT_LEN];
            report[..3].copy_from_slice(&[0x03, 0x08, percent]);
            report
        }
    }
}

/// Build the device reset feature report.
pub fn build_reset_report(descriptor: &DeviceDescriptor) -> Vec<u8> {
    match protocol(descriptor) {
        Protocol::Original | Protocol::Mini => {
            let mut report = vec![0u8; V1_FEATURE_REPORT_LEN];
            report[..2].copy_from_slice(&[0x0B, 0x63]);
            report
        }
        Protocol::V2 => {
            let mut report = vec![0u8; V2_FEATURE_REPORT_LEN];
            report[..2].copy_from_slice(&[0x03, 0x02]);
            report
        }
    }
}

/// Parse key states from a raw input report.
///
/// Returns one entry per logical key on the device; missing bytes are treated
/// as released. v1 reports start at offset 1 and v2 reports at offset 4.
pub fn parse_key_states_report(descriptor: &DeviceDescriptor, report: &[u8]) -> Vec<bool> {
    let offset = match protocol(descriptor) {
        Protocol::Original | Protocol::Mini => 1,
        Protocol::V2 => 4,
    };
    let key_count = descriptor.kind.key_count();
    (0..key_count)
        .map(|logical| {
            let wire = usize::from(wire_key_index(descriptor, logical as u8));
            report.get(offset + wire).is_some_and(|&state| state != 0)
        })
        .collect()
}

/// Split and frame a JPEG image for the Stream Deck+ `800x100` touchstrip.
///
/// Supports full-strip updates (`x = 0, y = 0, width = 800, height = 100`) as
/// well as arbitrary sub-rectangles (such as `200x100` per-dial segments).
/// Uses 1024-byte `0x02 0x0C` output reports with a 16-byte header.
pub fn build_touchstrip_image_reports(
    descriptor: &DeviceDescriptor,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    encoded_jpeg: &[u8],
) -> Result<Vec<Vec<u8>>, StreamDeckError> {
    let Some((strip_w, strip_h)) = descriptor.touchstrip_size() else {
        return Err(StreamDeckError::UnsupportedDevice(
            descriptor.name.to_string(),
        ));
    };
    if width == 0 || height == 0 {
        return Err(StreamDeckError::ImageEncoding(
            "touchstrip region dimensions must be non-zero".into(),
        ));
    }
    let end_x = x.checked_add(width);
    let end_y = y.checked_add(height);
    if end_x.is_none_or(|ex| ex > strip_w) || end_y.is_none_or(|ey| ey > strip_h) {
        return Err(StreamDeckError::ImageEncoding(format!(
            "touchstrip region ({x},{y})+{width}x{height} exceeds {strip_w}x{strip_h}"
        )));
    }
    if encoded_jpeg.is_empty() {
        return Err(StreamDeckError::ImageEncoding(
            "touchstrip JPEG payload must not be empty".into(),
        ));
    }

    let payload_len = PLUS_TOUCHSTRIP_REPORT_LEN - PLUS_TOUCHSTRIP_HEADER_LEN;
    let page_count = encoded_jpeg.len().div_ceil(payload_len);
    let mut reports = Vec::with_capacity(page_count);

    for (page, chunk) in encoded_jpeg.chunks(payload_len).enumerate() {
        let is_last = page + 1 == page_count;
        let mut report = vec![0u8; PLUS_TOUCHSTRIP_REPORT_LEN];
        report[0] = 0x02;
        report[1] = 0x0C;
        report[2..4].copy_from_slice(&x.to_le_bytes());
        report[4..6].copy_from_slice(&y.to_le_bytes());
        report[6..8].copy_from_slice(&width.to_le_bytes());
        report[8..10].copy_from_slice(&height.to_le_bytes());
        report[10] = u8::from(is_last);
        report[11..13].copy_from_slice(&(page as u16).to_le_bytes());
        report[13..15].copy_from_slice(&(chunk.len() as u16).to_le_bytes());
        report[15] = 0x00;
        report[PLUS_TOUCHSTRIP_HEADER_LEN..PLUS_TOUCHSTRIP_HEADER_LEN + chunk.len()]
            .copy_from_slice(chunk);
        reports.push(report);
    }

    Ok(reports)
}

/// Split and frame a JPEG image for the Stream Deck Neo `248x58` infobar.
///
/// Uses 1024-byte `0x02 0x0B` output reports with an 8-byte header.
pub fn build_infobar_image_reports(
    descriptor: &DeviceDescriptor,
    encoded_jpeg: &[u8],
) -> Result<Vec<Vec<u8>>, StreamDeckError> {
    if !descriptor.has_infobar() {
        return Err(StreamDeckError::UnsupportedDevice(
            descriptor.name.to_string(),
        ));
    }
    if encoded_jpeg.is_empty() {
        return Err(StreamDeckError::ImageEncoding(
            "infobar JPEG payload must not be empty".into(),
        ));
    }

    let payload_len = V2_IMAGE_REPORT_LEN - V2_IMAGE_HEADER_LEN;
    let page_count = encoded_jpeg.len().div_ceil(payload_len);
    let mut reports = Vec::with_capacity(page_count);

    for (page, chunk) in encoded_jpeg.chunks(payload_len).enumerate() {
        let is_last = page + 1 == page_count;
        let mut report = vec![0u8; V2_IMAGE_REPORT_LEN];
        report[0] = 0x02;
        report[1] = 0x0B;
        report[2] = 0x00;
        report[3] = u8::from(is_last);
        report[4..6].copy_from_slice(&(chunk.len() as u16).to_le_bytes());
        report[6..8].copy_from_slice(&(page as u16).to_le_bytes());
        report[V2_IMAGE_HEADER_LEN..V2_IMAGE_HEADER_LEN + chunk.len()].copy_from_slice(chunk);
        reports.push(report);
    }

    Ok(reports)
}

/// Decoded low-level HID input report from any supported Stream Deck model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardwareInputReport {
    /// LCD/pedal key states, plus capacitive touch point states on Stream Deck Neo.
    Keys {
        keys: Vec<bool>,
        touch_points: Vec<bool>,
    },
    /// Stream Deck+ rotary dial press/release state array (4 dials).
    DialsPressed(Vec<bool>),
    /// Stream Deck+ rotary dial rotation deltas (4 dials; positive = CW, negative = CCW).
    DialsRotated(Vec<i8>),
    /// Stream Deck+ touchstrip short tap (`long = false`) or long press (`long = true`).
    TouchTap { x: u16, y: u16, long: bool },
    /// Stream Deck+ touchstrip swipe gesture.
    TouchSwipe {
        start_x: u16,
        start_y: u16,
        end_x: u16,
        end_y: u16,
    },
    /// Unrecognized or malformed input report.
    Unknown,
}

fn read_u16_le(slice: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = slice.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

/// Parse any raw HID input report according to the device's hardware protocol.
pub fn parse_input_report(descriptor: &DeviceDescriptor, report: &[u8]) -> HardwareInputReport {
    if report.first() != Some(&0x01) {
        return HardwareInputReport::Unknown;
    }

    match protocol(descriptor) {
        Protocol::Original | Protocol::Mini => HardwareInputReport::Keys {
            keys: parse_key_states_report(descriptor, report),
            touch_points: Vec::new(),
        },
        Protocol::V2 => {
            let Some(&cmd) = report.get(1) else {
                return HardwareInputReport::Unknown;
            };
            match cmd {
                0x00 => {
                    let keys = parse_key_states_report(descriptor, report);
                    let tp_count = usize::from(descriptor.touch_point_count());
                    let tp_offset = 4 + descriptor.kind.key_count();
                    let touch_points = (0..tp_count)
                        .map(|idx| report.get(tp_offset + idx).is_some_and(|&b| b != 0))
                        .collect();
                    HardwareInputReport::Keys { keys, touch_points }
                }
                // Stream Deck+ touchstrip events.
                0x02 if descriptor.has_touchstrip() => {
                    let Some(&event_type) = report.get(4) else {
                        return HardwareInputReport::Unknown;
                    };
                    match event_type {
                        0x01 | 0x02 => {
                            let (Some(x), Some(y)) =
                                (read_u16_le(report, 6), read_u16_le(report, 8))
                            else {
                                return HardwareInputReport::Unknown;
                            };
                            HardwareInputReport::TouchTap {
                                x,
                                y,
                                long: event_type == 0x02,
                            }
                        }
                        0x03 => {
                            let (Some(start_x), Some(start_y), Some(end_x), Some(end_y)) = (
                                read_u16_le(report, 6),
                                read_u16_le(report, 8),
                                read_u16_le(report, 10),
                                read_u16_le(report, 12),
                            ) else {
                                return HardwareInputReport::Unknown;
                            };
                            HardwareInputReport::TouchSwipe {
                                start_x,
                                start_y,
                                end_x,
                                end_y,
                            }
                        }
                        _ => HardwareInputReport::Unknown,
                    }
                }
                // Stream Deck+ rotary encoder (dial) events.
                0x03 if descriptor.dial_count > 0 => {
                    let Some(&event_type) = report.get(4) else {
                        return HardwareInputReport::Unknown;
                    };
                    let dial_count = usize::from(descriptor.dial_count);
                    match event_type {
                        0x00 => {
                            let states = (0..dial_count)
                                .map(|i| report.get(5 + i).is_some_and(|&b| b != 0))
                                .collect();
                            HardwareInputReport::DialsPressed(states)
                        }
                        0x01 => {
                            let deltas = (0..dial_count)
                                .map(|i| report.get(5 + i).map_or(0i8, |&b| b as i8))
                                .collect();
                            HardwareInputReport::DialsRotated(deltas)
                        }
                        _ => HardwareInputReport::Unknown,
                    }
                }
                _ => HardwareInputReport::Unknown,
            }
        }
    }
}

/// Stateful per-device decoder that converts raw HID input reports into edge-triggered
/// [`DeckInput`] events (keys, Stream Deck+ dials & touchstrip, Stream Deck Neo touch points).
#[derive(Debug, Default, Clone)]
pub struct InputReportDecoder {
    prev_keys: Vec<bool>,
    prev_dials: Vec<bool>,
    prev_touch_points: Vec<bool>,
}

impl InputReportDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decode a raw HID input report and return all discrete [`DeckInput`] events.
    pub fn decode(&mut self, descriptor: &DeviceDescriptor, report: &[u8]) -> Vec<DeckInput> {
        let mut out = Vec::new();
        match parse_input_report(descriptor, report) {
            HardwareInputReport::Keys { keys, touch_points } => {
                self.prev_keys.resize(keys.len(), false);
                for (key_index, (&curr, prev)) in
                    keys.iter().zip(self.prev_keys.iter_mut()).enumerate()
                {
                    if curr && !*prev {
                        out.push(DeckInput::KeyPress { key_index });
                    } else if !curr && *prev {
                        out.push(DeckInput::KeyRelease { key_index });
                    }
                    *prev = curr;
                }

                self.prev_touch_points.resize(touch_points.len(), false);
                for (point_index, (&curr, prev)) in touch_points
                    .iter()
                    .zip(self.prev_touch_points.iter_mut())
                    .enumerate()
                {
                    if curr && !*prev {
                        out.push(DeckInput::TouchPointPress { point_index });
                    } else if !curr && *prev {
                        out.push(DeckInput::TouchPointRelease { point_index });
                    }
                    *prev = curr;
                }
            }
            HardwareInputReport::DialsPressed(dials) => {
                self.prev_dials.resize(dials.len(), false);
                for (dial_index, (&curr, prev)) in
                    dials.iter().zip(self.prev_dials.iter_mut()).enumerate()
                {
                    if curr && !*prev {
                        out.push(DeckInput::DialPress { dial_index });
                    } else if !curr && *prev {
                        out.push(DeckInput::DialRelease { dial_index });
                    }
                    *prev = curr;
                }
            }
            HardwareInputReport::DialsRotated(deltas) => {
                for (dial_index, delta) in deltas.into_iter().enumerate() {
                    if delta != 0 {
                        out.push(DeckInput::DialRotate {
                            dial_index,
                            delta: i32::from(delta),
                        });
                    }
                }
            }
            HardwareInputReport::TouchTap { x, y, long } => {
                out.push(DeckInput::TouchTap { x, y, long });
            }
            HardwareInputReport::TouchSwipe {
                start_x,
                start_y,
                end_x,
                end_y,
            } => {
                out.push(DeckInput::TouchSwipe {
                    start_x,
                    start_y,
                    end_x,
                    end_y,
                });
            }
            HardwareInputReport::Unknown => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(kind: DeckDeviceKind) -> &'static DeviceDescriptor {
        DeviceDescriptor::for_kind(kind).expect("descriptor for kind")
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn original_v1_image_reports_are_8191_bytes_and_reassemble() {
        let desc = descriptor(DeckDeviceKind::ElgatoOriginal);
        let encoded = pattern(9000);
        let reports = build_key_image_reports(desc, 0, &encoded).unwrap();

        assert_eq!(reports.len(), 2);
        assert!(reports.iter().all(|r| r.len() == 8191));
        assert_eq!(&reports[0][..2], &[0x02, 0x01]);
        assert_eq!(reports[0][2], 1);
        assert_eq!(reports[0][4], 0);
        // Original key 0 mirrors to wire column 4, then +1.
        assert_eq!(reports[0][5], 5);
        assert!(reports[0][6..16].iter().all(|&b| b == 0));
        assert_eq!(reports[1][2], 2);
        assert_eq!(reports[1][4], 1);

        let mut reassembled: Vec<u8> = reports
            .iter()
            .flat_map(|r| r[16..].iter().copied())
            .collect();
        assert!(reports[1][16 + (9000 - 8175)..].iter().all(|&b| b == 0));
        reassembled.truncate(encoded.len());
        assert_eq!(reassembled, encoded);
    }

    #[test]
    fn mini_v1_image_reports_are_1024_bytes_and_reassemble() {
        let desc = descriptor(DeckDeviceKind::ElgatoMini);
        let encoded = pattern(2500);
        let reports = build_key_image_reports(desc, 2, &encoded).unwrap();

        assert_eq!(reports.len(), 3);
        for (page, report) in reports.iter().enumerate() {
            assert_eq!(report.len(), 1024);
            assert_eq!(&report[..2], &[0x02, 0x01]);
            assert_eq!(report[2], page as u8);
            assert_eq!(report[4], u8::from(page == 2));
            assert_eq!(report[5], 3);
            assert!(report[6..16].iter().all(|&b| b == 0));
        }
        assert!(reports[2][16 + (2500 - 2016)..].iter().all(|&b| b == 0));

        let mut reassembled: Vec<u8> = reports
            .iter()
            .flat_map(|r| r[16..].iter().copied())
            .collect();
        reassembled.truncate(encoded.len());
        assert_eq!(reassembled, encoded);
    }

    #[test]
    fn v2_image_reports_use_le_header_and_reassemble() {
        let encoded = pattern(2500);
        for kind in [
            DeckDeviceKind::ElgatoMk2,
            DeckDeviceKind::ElgatoXl,
            DeckDeviceKind::ElgatoPlus,
            DeckDeviceKind::ElgatoNeo,
        ] {
            let desc = descriptor(kind);
            let key_index = 1;
            let reports = build_key_image_reports(desc, key_index, &encoded).unwrap();
            assert_eq!(reports.len(), 3, "{kind:?}");

            let mut reassembled = Vec::new();
            for (page, report) in reports.iter().enumerate() {
                assert_eq!(report.len(), 1024);
                assert_eq!(&report[..2], &[0x02, 0x07]);
                assert_eq!(report[2], key_index);
                assert_eq!(report[3], u8::from(page == 2));
                let len = usize::from(u16::from_le_bytes(report[4..6].try_into().unwrap()));
                let report_page = usize::from(u16::from_le_bytes(report[6..8].try_into().unwrap()));
                assert_eq!(report_page, page);
                let expected_len = if page < 2 { 1016 } else { 2500 - 2 * 1016 };
                assert_eq!(len, expected_len);
                assert!(report[8 + len..].iter().all(|&b| b == 0));
                reassembled.extend_from_slice(&report[8..8 + len]);
            }
            assert_eq!(reassembled, encoded, "{kind:?}");
        }

        let report = build_key_image_reports(
            descriptor(DeckDeviceKind::ElgatoMk2),
            0,
            &[0xAA, 0xBB, 0xCC],
        )
        .unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0][3], 1);
        assert_eq!(&report[0][4..6], &[3, 0]);
        assert_eq!(&report[0][8..11], &[0xAA, 0xBB, 0xCC]);
    }

    #[test]
    fn image_reports_validate_key_range_and_display() {
        let mk2 = descriptor(DeckDeviceKind::ElgatoMk2);
        assert_eq!(
            build_key_image_reports(mk2, 15, &[1]),
            Err(StreamDeckError::KeyOutOfRange {
                key_index: 15,
                key_count: 15
            })
        );
        let pedal = descriptor(DeckDeviceKind::ElgatoPedal);
        assert!(matches!(
            build_key_image_reports(pedal, 0, &[1]),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
        let plus = descriptor(DeckDeviceKind::ElgatoPlus);
        assert_eq!(
            build_key_image_reports(plus, 8, &[1]),
            Err(StreamDeckError::KeyOutOfRange {
                key_index: 8,
                key_count: 8
            })
        );
    }

    #[test]
    fn brightness_reports_match_protocol() {
        for kind in [DeckDeviceKind::ElgatoOriginal, DeckDeviceKind::ElgatoMini] {
            let report = build_brightness_report(descriptor(kind), 75);
            assert_eq!(report.len(), 17);
            assert_eq!(&report[..6], &[0x05, 0x55, 0xAA, 0xD1, 0x01, 75]);
            assert!(report[6..].iter().all(|&b| b == 0));

            let clamped = build_brightness_report(descriptor(kind), 200);
            assert_eq!(clamped[5], 100);
        }

        for kind in [
            DeckDeviceKind::ElgatoMk2,
            DeckDeviceKind::ElgatoXl,
            DeckDeviceKind::ElgatoPlus,
            DeckDeviceKind::ElgatoNeo,
        ] {
            let report = build_brightness_report(descriptor(kind), 40);
            assert_eq!(report.len(), 32);
            assert_eq!(&report[..3], &[0x03, 0x08, 40]);
            assert!(report[3..].iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn reset_reports_match_protocol() {
        for kind in [DeckDeviceKind::ElgatoOriginal, DeckDeviceKind::ElgatoMini] {
            let report = build_reset_report(descriptor(kind));
            assert_eq!(report.len(), 17);
            assert_eq!(&report[..2], &[0x0B, 0x63]);
            assert!(report[2..].iter().all(|&b| b == 0));
        }

        for kind in [
            DeckDeviceKind::ElgatoMk2,
            DeckDeviceKind::ElgatoXl,
            DeckDeviceKind::ElgatoPlus,
            DeckDeviceKind::ElgatoNeo,
        ] {
            let report = build_reset_report(descriptor(kind));
            assert_eq!(report.len(), 32);
            assert_eq!(&report[..2], &[0x03, 0x02]);
            assert!(report[2..].iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn parse_key_states_uses_protocol_offset_and_key_order() {
        let mini = descriptor(DeckDeviceKind::ElgatoMini);
        assert_eq!(
            parse_key_states_report(mini, &[0x01, 1, 0, 1, 0, 0, 1]),
            vec![true, false, true, false, false, true]
        );

        let original = descriptor(DeckDeviceKind::ElgatoOriginal);
        let mut logical = vec![false; 15];
        logical[0] = true;
        logical[7] = true;
        let mut raw = vec![0u8; 16];
        raw[0] = 0x01;
        for (i, &pressed) in logical.iter().enumerate() {
            raw[1 + wire_key_index(original, i as u8) as usize] = u8::from(pressed);
        }
        // Logical key 0 maps to mirrored wire column 4.
        assert_eq!(raw[1], 0);
        assert_eq!(raw[5], 1);
        assert_eq!(raw[8], 1);
        assert_eq!(parse_key_states_report(original, &raw), logical);

        let mk2 = descriptor(DeckDeviceKind::ElgatoMk2);
        let mut raw = vec![0u8; 4 + 15];
        raw[0..4].copy_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        for (i, slot) in raw[4..].iter_mut().enumerate() {
            *slot = u8::from(i % 2 == 0);
        }
        let parsed = parse_key_states_report(mk2, &raw);
        assert_eq!(parsed.len(), 15);
        assert_eq!(parsed, (0..15).map(|i| i % 2 == 0).collect::<Vec<_>>());

        let neo = descriptor(DeckDeviceKind::ElgatoNeo);
        let mut raw = vec![0u8; 4 + 8 + 2];
        raw[0] = 0x01;
        raw[5] = 1;
        raw[12] = 1;
        raw[13] = 1;
        assert_eq!(
            parse_key_states_report(neo, &raw),
            vec![false, true, false, false, false, false, false, false]
        );

        let pedal = descriptor(DeckDeviceKind::ElgatoPedal);
        assert_eq!(
            parse_key_states_report(pedal, &[0x01, 0, 0, 0, 0, 0, 1]),
            vec![false, false, true]
        );

        // Short reports pad missing keys as released.
        assert_eq!(
            parse_key_states_report(mini, &[0x01, 1]),
            vec![true, false, false, false, false, false]
        );
        assert_eq!(parse_key_states_report(mini, &[]).len(), 6);
    }

    #[test]
    fn plus_touchstrip_reports_frame_full_and_segment_updates() {
        let plus = descriptor(DeckDeviceKind::ElgatoPlus);
        let payload = pattern(2500);

        // Full 800x100 strip
        let full = build_touchstrip_image_reports(plus, 0, 0, 800, 100, &payload).unwrap();
        assert_eq!(full.len(), 3); // 1008 + 1008 + 484
        let mut reassembled = Vec::new();
        for (page, report) in full.iter().enumerate() {
            assert_eq!(report.len(), 1024);
            assert_eq!(&report[0..2], &[0x02, 0x0C]);
            assert_eq!(u16::from_le_bytes(report[2..4].try_into().unwrap()), 0);
            assert_eq!(u16::from_le_bytes(report[4..6].try_into().unwrap()), 0);
            assert_eq!(u16::from_le_bytes(report[6..8].try_into().unwrap()), 800);
            assert_eq!(u16::from_le_bytes(report[8..10].try_into().unwrap()), 100);
            assert_eq!(report[10], u8::from(page == 2));
            assert_eq!(
                u16::from_le_bytes(report[11..13].try_into().unwrap()),
                page as u16
            );
            let len = usize::from(u16::from_le_bytes(report[13..15].try_into().unwrap()));
            assert_eq!(report[15], 0);
            reassembled.extend_from_slice(&report[16..16 + len]);
        }
        assert_eq!(reassembled, payload);

        // Single dial segment (segment 2: x=400, y=0, 200x100)
        let seg = build_touchstrip_image_reports(plus, 400, 0, 200, 100, &[0xFF, 0xD8, 0xFF, 0xD9])
            .unwrap();
        assert_eq!(seg.len(), 1);
        assert_eq!(u16::from_le_bytes(seg[0][2..4].try_into().unwrap()), 400);
        assert_eq!(u16::from_le_bytes(seg[0][6..8].try_into().unwrap()), 200);
        assert_eq!(seg[0][10], 1);

        // Bounds and device validation
        assert!(matches!(
            build_touchstrip_image_reports(plus, 700, 0, 200, 100, &[1]),
            Err(StreamDeckError::ImageEncoding(_))
        ));
        assert!(matches!(
            build_touchstrip_image_reports(plus, 0, 0, 0, 100, &[1]),
            Err(StreamDeckError::ImageEncoding(_))
        ));
        let mk2 = descriptor(DeckDeviceKind::ElgatoMk2);
        assert!(matches!(
            build_touchstrip_image_reports(mk2, 0, 0, 800, 100, &[1]),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
    }

    #[test]
    fn neo_infobar_reports_frame_and_validate() {
        let neo = descriptor(DeckDeviceKind::ElgatoNeo);
        let payload = pattern(2100);
        let reports = build_infobar_image_reports(neo, &payload).unwrap();
        assert_eq!(reports.len(), 3); // 1016 + 1016 + 68
        let mut reassembled = Vec::new();
        for (page, report) in reports.iter().enumerate() {
            assert_eq!(report.len(), 1024);
            assert_eq!(&report[0..3], &[0x02, 0x0B, 0x00]);
            assert_eq!(report[3], u8::from(page == 2));
            let len = usize::from(u16::from_le_bytes(report[4..6].try_into().unwrap()));
            let p = usize::from(u16::from_le_bytes(report[6..8].try_into().unwrap()));
            assert_eq!(p, page);
            reassembled.extend_from_slice(&report[8..8 + len]);
        }
        assert_eq!(reassembled, payload);

        let plus = descriptor(DeckDeviceKind::ElgatoPlus);
        assert!(matches!(
            build_infobar_image_reports(plus, &[1, 2, 3]),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
        assert!(matches!(
            build_infobar_image_reports(neo, &[]),
            Err(StreamDeckError::ImageEncoding(_))
        ));
    }

    #[test]
    fn plus_dial_and_touch_reports_decode_to_deck_inputs() {
        let plus = descriptor(DeckDeviceKind::ElgatoPlus);
        let mut decoder = InputReportDecoder::new();

        // Dial press (dials 0 and 3 pressed)
        let mut dial_press = vec![0u8; 9];
        dial_press[0] = 0x01;
        dial_press[1] = 0x03;
        dial_press[4] = 0x00;
        dial_press[5] = 1;
        dial_press[8] = 1;
        assert_eq!(
            decoder.decode(plus, &dial_press),
            vec![
                DeckInput::DialPress { dial_index: 0 },
                DeckInput::DialPress { dial_index: 3 },
            ]
        );

        // Dial 0 released, dial 3 still held
        dial_press[5] = 0;
        assert_eq!(
            decoder.decode(plus, &dial_press),
            vec![DeckInput::DialRelease { dial_index: 0 }]
        );

        // Dial rotation: dial 1 CW (+2), dial 2 CCW (-3)
        let mut dial_rot = vec![0u8; 9];
        dial_rot[0] = 0x01;
        dial_rot[1] = 0x03;
        dial_rot[4] = 0x01;
        dial_rot[6] = 2u8;
        dial_rot[7] = (-3i8) as u8;
        assert_eq!(
            decoder.decode(plus, &dial_rot),
            vec![
                DeckInput::DialRotate {
                    dial_index: 1,
                    delta: 2
                },
                DeckInput::DialRotate {
                    dial_index: 2,
                    delta: -3
                },
            ]
        );

        // Short tap at (320, 50)
        let mut tap = vec![0u8; 14];
        tap[0] = 0x01;
        tap[1] = 0x02;
        tap[4] = 0x01;
        tap[6..8].copy_from_slice(&320u16.to_le_bytes());
        tap[8..10].copy_from_slice(&50u16.to_le_bytes());
        assert_eq!(
            decoder.decode(plus, &tap),
            vec![DeckInput::TouchTap {
                x: 320,
                y: 50,
                long: false
            }]
        );

        // Long press at (600, 25)
        tap[4] = 0x02;
        tap[6..8].copy_from_slice(&600u16.to_le_bytes());
        tap[8..10].copy_from_slice(&25u16.to_le_bytes());
        assert_eq!(
            decoder.decode(plus, &tap),
            vec![DeckInput::TouchTap {
                x: 600,
                y: 25,
                long: true
            }]
        );

        // Swipe from (100, 40) to (700, 45)
        let mut swipe = vec![0u8; 14];
        swipe[0] = 0x01;
        swipe[1] = 0x02;
        swipe[4] = 0x03;
        swipe[6..8].copy_from_slice(&100u16.to_le_bytes());
        swipe[8..10].copy_from_slice(&40u16.to_le_bytes());
        swipe[10..12].copy_from_slice(&700u16.to_le_bytes());
        swipe[12..14].copy_from_slice(&45u16.to_le_bytes());
        assert_eq!(
            decoder.decode(plus, &swipe),
            vec![DeckInput::TouchSwipe {
                start_x: 100,
                start_y: 40,
                end_x: 700,
                end_y: 45,
            }]
        );
    }

    #[test]
    fn neo_touch_points_decode_independently_from_lcd_keys() {
        let neo = descriptor(DeckDeviceKind::ElgatoNeo);
        let mut decoder = InputReportDecoder::new();

        // Key 1 pressed + left touch point (0) pressed
        let mut raw = vec![0u8; 4 + 8 + 2];
        raw[0] = 0x01;
        raw[1] = 0x00;
        raw[4 + 1] = 1;
        raw[4 + 8] = 1; // left touch point
        assert_eq!(
            decoder.decode(neo, &raw),
            vec![
                DeckInput::KeyPress { key_index: 1 },
                DeckInput::TouchPointPress { point_index: 0 },
            ]
        );

        // Release left touch point, press right touch point (1)
        raw[4 + 8] = 0;
        raw[4 + 9] = 1;
        assert_eq!(
            decoder.decode(neo, &raw),
            vec![
                DeckInput::TouchPointRelease { point_index: 0 },
                DeckInput::TouchPointPress { point_index: 1 },
            ]
        );
    }
}
