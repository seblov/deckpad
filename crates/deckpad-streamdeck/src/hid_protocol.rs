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
use crate::device::DeviceDescriptor;
use deckpad_core::deck::DeckDeviceKind;

const ORIGINAL_IMAGE_REPORT_LEN: usize = 8191;
const MINI_IMAGE_REPORT_LEN: usize = 1024;
const V1_IMAGE_HEADER_LEN: usize = 16;
const V2_IMAGE_REPORT_LEN: usize = 1024;
const V2_IMAGE_HEADER_LEN: usize = 8;
const V1_FEATURE_REPORT_LEN: usize = 17;
const V2_FEATURE_REPORT_LEN: usize = 32;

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
}
