//! Key image encoders for Elgato Stream Deck hardware.
//!
//! Original and Mini family decks expect 24-bit bottom-up BMP; MK.2, XL, Plus
//! and Neo decks expect JPEG. [`encode_for_device`] applies the descriptor's
//! upload rotation before encoding.

use crate::StreamDeckError;
use crate::device::{DeviceDescriptor, ImageFormat};
use crate::renderer::RgbaImage;
use jpeg_encoder::{ColorType, Encoder};

/// Default JPEG quality for hardware key images.
pub const DEFAULT_JPEG_QUALITY: u8 = 85;

const BMP_FILE_HEADER_LEN: usize = 14;
const BMP_INFO_HEADER_LEN: usize = 40;
const BMP_PIXEL_OFFSET: usize = BMP_FILE_HEADER_LEN + BMP_INFO_HEADER_LEN;
/// 72 DPI expressed in pixels per metre, the conventional BMP default.
const BMP_PIXELS_PER_METRE: u32 = 2835;

/// Encode an RGBA image as a 24-bit BGR, bottom-up Windows BMP.
///
/// Alpha is ignored; BMP has no alpha channel in this format.
pub fn encode_bmp(image: &RgbaImage) -> Vec<u8> {
    let width = image.width as usize;
    let height = image.height as usize;
    let row_stride = (width * 3 + 3) & !3;
    let pixel_data_len = row_stride * height;
    let file_len = BMP_PIXEL_OFFSET + pixel_data_len;

    let mut out = Vec::with_capacity(file_len);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_len as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(BMP_PIXEL_OFFSET as u32).to_le_bytes());

    out.extend_from_slice(&(BMP_INFO_HEADER_LEN as u32).to_le_bytes());
    out.extend_from_slice(&(image.width as i32).to_le_bytes());
    out.extend_from_slice(&(image.height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixel_data_len as u32).to_le_bytes());
    out.extend_from_slice(&BMP_PIXELS_PER_METRE.to_le_bytes());
    out.extend_from_slice(&BMP_PIXELS_PER_METRE.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    debug_assert_eq!(out.len(), BMP_PIXEL_OFFSET);

    // Positive BMP height means rows are stored bottom-up.
    for y in (0..image.height).rev() {
        for x in 0..image.width {
            let idx = (y as usize * width + x as usize) * 4;
            let px = image.pixels.get(idx..idx + 4).unwrap_or(&[0, 0, 0, 0]);
            out.push(px[2]);
            out.push(px[1]);
            out.push(px[0]);
        }
        out.resize(out.len() + (row_stride - width * 3), 0);
    }

    out
}

/// Encode an RGBA image as a baseline JPEG at `quality` (clamped to `1..=100`).
pub fn encode_jpeg(image: &RgbaImage, quality: u8) -> Result<Vec<u8>, StreamDeckError> {
    let width = u16::try_from(image.width).map_err(|_| {
        StreamDeckError::ImageEncoding(format!("width {} exceeds 65535", image.width))
    })?;
    let height = u16::try_from(image.height).map_err(|_| {
        StreamDeckError::ImageEncoding(format!("height {} exceeds 65535", image.height))
    })?;

    let mut out = Vec::new();
    let encoder = Encoder::new(&mut out, quality.clamp(1, 100));
    encoder
        .encode(&image.pixels, width, height, ColorType::Rgba)
        .map_err(|err| StreamDeckError::ImageEncoding(err.to_string()))?;
    Ok(out)
}

/// Rotate `image` for the device and encode it in the descriptor's format.
pub fn encode_for_device(
    image: &RgbaImage,
    descriptor: &DeviceDescriptor,
) -> Result<Vec<u8>, StreamDeckError> {
    let format = descriptor
        .image_format
        .ok_or_else(|| StreamDeckError::UnsupportedDevice(descriptor.name.to_string()))?;
    let rotated = image.rotated(descriptor.image_rotation);
    match format {
        ImageFormat::Bmp => Ok(encode_bmp(&rotated)),
        ImageFormat::Jpeg => encode_jpeg(&rotated, DEFAULT_JPEG_QUALITY),
    }
}

/// Encode a Stream Deck+ touchstrip (or segment) image as JPEG without rotation.
pub fn encode_touchstrip_jpeg(image: &RgbaImage) -> Result<Vec<u8>, StreamDeckError> {
    if image.width == 0 || image.height == 0 {
        return Err(StreamDeckError::ImageEncoding(
            "touchstrip image dimensions must be non-zero".into(),
        ));
    }
    encode_jpeg(image, DEFAULT_JPEG_QUALITY)
}

/// Rotate and encode a Stream Deck Neo infobar image (`248x58`, rotated 180°) as JPEG.
pub fn encode_neo_infobar_jpeg(image: &RgbaImage) -> Result<Vec<u8>, StreamDeckError> {
    if image.width != 248 || image.height != 58 {
        return Err(StreamDeckError::ImageEncoding(format!(
            "Neo infobar image must be 248x58, got {}x{}",
            image.width, image.height
        )));
    }
    let rotated = image.rotate_180();
    encode_jpeg(&rotated, DEFAULT_JPEG_QUALITY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{ImageRotation, pid};
    use deckpad_core::deck::DeckDeviceKind;

    fn sample_image() -> RgbaImage {
        let mut img = RgbaImage::new(2, 2, [0, 0, 0, 255]);
        img.set_pixel(0, 0, [255, 0, 0, 255]);
        img.set_pixel(1, 0, [0, 255, 0, 200]);
        img.set_pixel(0, 1, [0, 0, 255, 255]);
        img.set_pixel(1, 1, [255, 255, 255, 255]);
        img
    }

    fn descriptor(kind: DeckDeviceKind) -> &'static DeviceDescriptor {
        DeviceDescriptor::for_kind(kind).expect("descriptor for kind")
    }

    #[test]
    fn bmp_header_and_pixels_are_bottom_up_bgr() {
        let bmp = encode_bmp(&sample_image());

        // 2 px * 3 bytes = 6 bytes, padded to 8-byte rows; 2 rows.
        assert_eq!(bmp.len(), 54 + 16);
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(u32::from_le_bytes(bmp[2..6].try_into().unwrap()), 70);
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54);
        assert_eq!(u32::from_le_bytes(bmp[14..18].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(bmp[18..22].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(bmp[22..26].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(bmp[26..28].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(bmp[28..30].try_into().unwrap()), 24);
        assert_eq!(u32::from_le_bytes(bmp[30..34].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(bmp[34..38].try_into().unwrap()), 16);

        // Bottom row first: blue, white, 2 pad bytes.
        assert_eq!(&bmp[54..62], &[255, 0, 0, 255, 255, 255, 0, 0]);
        // Top row: red, green (alpha ignored), 2 pad bytes.
        assert_eq!(&bmp[62..70], &[0, 0, 255, 0, 255, 0, 0, 0]);
    }

    #[test]
    fn jpeg_has_soi_eoi_and_rejects_zero_size() {
        let img = RgbaImage::new(16, 16, [30, 41, 59, 255]);
        let jpeg = encode_jpeg(&img, 85).unwrap();
        assert!(jpeg.len() > 4);
        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);

        let quality_zero = encode_jpeg(&img, 0).unwrap();
        assert_eq!(&quality_zero[0..2], &[0xFF, 0xD8]);
        assert_eq!(&quality_zero[quality_zero.len() - 2..], &[0xFF, 0xD9]);

        let empty = RgbaImage::new(0, 4, [0, 0, 0, 255]);
        assert!(matches!(
            encode_jpeg(&empty, 85),
            Err(StreamDeckError::ImageEncoding(_))
        ));
    }

    #[test]
    fn encode_for_device_rotates_and_selects_format() {
        let mini = descriptor(DeckDeviceKind::ElgatoMini);
        assert_eq!(ImageRotation::Clockwise90, mini.image_rotation);
        let img = sample_image();
        let mini_bmp = encode_for_device(&img, mini).unwrap();
        // A non-square image proves Clockwise90 swaps width and height.
        let mut wide = RgbaImage::new(3, 2, [1, 2, 3, 255]);
        wide.set_pixel(0, 0, [255, 0, 0, 255]);
        let rotated_bmp = encode_for_device(&wide, mini).unwrap();
        assert_eq!(rotated_bmp, encode_bmp(&wide.rotate_90_clockwise()));
        assert_eq!(
            i32::from_le_bytes(rotated_bmp[18..22].try_into().unwrap()),
            2
        );
        assert_eq!(
            i32::from_le_bytes(rotated_bmp[22..26].try_into().unwrap()),
            3
        );
        assert_eq!(mini_bmp, encode_bmp(&img.rotate_90_clockwise()));

        let original = descriptor(DeckDeviceKind::ElgatoOriginal);
        assert_eq!(
            encode_for_device(&wide, original).unwrap(),
            encode_bmp(&wide.rotate_180())
        );

        let mk2 = descriptor(DeckDeviceKind::ElgatoMk2);
        let jpeg = encode_for_device(&img, mk2).unwrap();
        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);
        assert_eq!(
            jpeg,
            encode_jpeg(&img.rotate_180(), DEFAULT_JPEG_QUALITY).unwrap()
        );

        let plus = descriptor(DeckDeviceKind::ElgatoPlus);
        assert_eq!(
            encode_for_device(&wide, plus).unwrap(),
            encode_jpeg(&wide, DEFAULT_JPEG_QUALITY).unwrap()
        );

        let pedal = descriptor(DeckDeviceKind::ElgatoPedal);
        assert!(matches!(
            encode_for_device(&img, pedal),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
        assert!(DeviceDescriptor::from_product_id(pid::PEDAL).is_some());
    }

    #[test]
    fn encode_touchstrip_and_neo_infobar_jpegs() {
        let strip = RgbaImage::new(200, 100, [10, 20, 30, 255]);
        let strip_jpg = encode_touchstrip_jpeg(&strip).unwrap();
        assert_eq!(&strip_jpg[..2], &[0xFF, 0xD8]);
        assert_eq!(&strip_jpg[strip_jpg.len() - 2..], &[0xFF, 0xD9]);

        let neo_bar = RgbaImage::new(248, 58, [40, 50, 60, 255]);
        let neo_jpg = encode_neo_infobar_jpeg(&neo_bar).unwrap();
        assert_eq!(
            neo_jpg,
            encode_jpeg(&neo_bar.rotate_180(), DEFAULT_JPEG_QUALITY).unwrap()
        );

        let wrong_size = RgbaImage::new(100, 50, [0, 0, 0, 255]);
        assert!(matches!(
            encode_neo_infobar_jpeg(&wrong_size),
            Err(StreamDeckError::ImageEncoding(_))
        ));
    }
}
