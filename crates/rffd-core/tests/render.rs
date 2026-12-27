use flate2::{Compression, write::ZlibEncoder};
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use resvg::{tiny_skia, usvg};
use rffd_core::{
    AssetFilter, BitmapLibrary, SwfIndex, extract_assets, shape_to_svg, shape_to_svg_with_bitmaps,
};
use std::{error::Error, fs, io::Write};
use swf::{
    Color, FillStyle, Fixed8, Fixed16, Gradient, GradientInterpolation, GradientRecord,
    GradientSpread, Matrix, Point, PointDelta, Rectangle, Shape, ShapeFlag, ShapeRecord,
    ShapeStyles, StyleChangeData, Twips,
};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

fn compressed(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut writer = ZlibEncoder::new(Vec::new(), Compression::fast());
    writer.write_all(bytes)?;
    Ok(writer.finish()?)
}

fn movie(tags: &[(u16, Vec<u8>)]) -> Result<SwfIndex> {
    let mut bytes = b"FWS\x0b\0\0\0\0\0\0\x18\x01\0".to_vec();
    for (code, payload) in tags {
        bytes.extend_from_slice(&((code << 6) | 63).to_le_bytes());
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(payload);
    }
    bytes.extend_from_slice(&[0, 0]);
    let len = bytes.len() as u32;
    bytes[4..8].copy_from_slice(&len.to_le_bytes());
    Ok(SwfIndex::from_bytes(&bytes)?)
}

fn jpeg4_or_3(code: u16, offset_adjust: u32, alpha: &[u8]) -> Result<Vec<u8>> {
    let mut image = Vec::new();
    JpegEncoder::new_with_quality(&mut image, 98).encode(
        &[255, 0, 0, 255, 0, 0],
        2,
        1,
        ExtendedColorType::Rgb8,
    )?;
    let mut payload = vec![7, 0];
    payload.extend_from_slice(&(image.len() as u32 + offset_adjust).to_le_bytes());
    if code == 90 {
        payload.extend_from_slice(&[0, 0]);
    }
    payload.extend(image);
    payload.extend(compressed(alpha)?);
    Ok(payload)
}

#[test]
fn jpeg3_and_both_jpeg4_offsets_export_exact_alpha_and_color() -> Result {
    for (code, offset) in [(35, 0), (90, 0), (90, 2)] {
        let swf = movie(&[(code, jpeg4_or_3(code, offset, &[0, 129])?)])?;
        let out = tempfile::tempdir()?;
        let report = extract_assets(&swf, out.path(), AssetFilter::all())?;
        assert_eq!(report.images, 1, "{:?}", report.errors);
        let png = fs::read(out.path().join("images/image_7_tag0.png"))?;
        let rgba = image::load_from_memory(&png)?.into_rgba8();
        assert_eq!(rgba.dimensions(), (2, 1));
        assert_eq!(rgba[(0, 0)][3], 0);
        assert_eq!(rgba[(1, 0)][3], 129);
        assert!(rgba[(1, 0)][0] >= 250);
    }
    Ok(())
}

#[test]
fn reject_bad_pixel_data_and_isolate_image_failures() -> Result {
    let mut large = vec![2, 0, 5, 255, 255, 255, 255];
    large.extend(compressed(&[0])?);
    let mut short = vec![3, 0, 5, 1, 0, 1, 0];
    short.extend(compressed(&[0, 0])?);
    let mut good = vec![4, 0, 5, 1, 0, 1, 0];
    good.extend(compressed(&[128, 64, 0, 128])?);
    let swf = movie(&[
        (35, jpeg4_or_3(35, 0, &[0, 1, 2])?),
        (36, large),
        (36, short),
        (36, good),
    ])?;
    let out = tempfile::tempdir()?;
    let report = extract_assets(&swf, out.path(), AssetFilter::all())?;
    assert_eq!(report.errors.len(), 3);
    assert_eq!(report.images, 1);
    let rgba = BitmapLibrary::new(&swf).get(4)?.rgba()?;
    assert_eq!(rgba[(0, 0)].0, [128, 0, 255, 128]);
    Ok(())
}

fn change(x: i32, y: i32, left: u32, right: u32) -> ShapeRecord {
    ShapeRecord::StyleChange(Box::new(StyleChangeData {
        move_to: Some(Point::new(Twips::new(x), Twips::new(y))),
        fill_style_0: Some(left),
        fill_style_1: Some(right),
        line_style: None,
        new_styles: None,
    }))
}

fn edge(dx: i32, dy: i32) -> ShapeRecord {
    ShapeRecord::StraightEdge {
        delta: PointDelta::new(Twips::new(dx), Twips::new(dy)),
    }
}

fn two_squares(right: FillStyle) -> Shape {
    let bounds = Rectangle {
        x_min: Twips::ZERO,
        y_min: Twips::ZERO,
        x_max: Twips::new(400),
        y_max: Twips::new(200),
    };
    Shape {
        id: 1,
        version: 4,
        shape_bounds: bounds,
        edge_bounds: bounds,
        flags: ShapeFlag::NON_ZERO_WINDING_RULE,
        styles: ShapeStyles {
            fill_styles: vec![FillStyle::Color(Color::from_rgb(0xff0000, 255)), right],
            line_styles: vec![],
        },
        shape: vec![
            change(200, 0, 2, 1),
            edge(0, 200),
            change(0, 0, 0, 1),
            edge(200, 0),
            change(200, 200, 0, 1),
            edge(-200, 0),
            edge(0, -200),
            change(200, 0, 0, 2),
            edge(200, 0),
            edge(0, 200),
            edge(-200, 0),
        ],
    }
}

fn render(svg: &str) -> Result<tiny_skia::Pixmap> {
    roxmltree::Document::parse(svg)?;
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default())?;
    let mut pixmap = tiny_skia::Pixmap::new(20, 10).ok_or("size")?;
    resvg::render(
        &tree,
        tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    Ok(pixmap)
}

#[test]
fn shared_edges_reassemble_with_gradient_and_winding() -> Result {
    let gradient = Gradient {
        matrix: Matrix {
            a: Fixed16::from_f64(200. / 32768.),
            d: Fixed16::from_f64(200. / 32768.),
            tx: Twips::new(300),
            ty: Twips::new(100),
            ..Matrix::IDENTITY
        },
        spread: GradientSpread::Reflect,
        interpolation: GradientInterpolation::LinearRgb,
        records: vec![
            GradientRecord {
                ratio: 0,
                color: Color::from_rgb(0x00ff00, 255),
            },
            GradientRecord {
                ratio: 255,
                color: Color::from_rgb(0x0000ff, 128),
            },
        ],
    };
    let svg = shape_to_svg(&two_squares(FillStyle::LinearGradient(gradient.clone())));
    assert_eq!(svg.matches("<stop ").count(), 2);
    assert_eq!(svg.matches("Z\"").count(), 2);
    assert!(svg.contains("nonzero"));
    let pixels = render(&svg)?;
    assert_eq!(pixels.pixel(5, 5).ok_or("red")?.red(), 255);
    let left = pixels.pixel(10, 5).ok_or("first stop")?;
    let right = pixels.pixel(19, 5).ok_or("last stop")?;
    assert!(left.green() > left.blue() && right.blue() > right.green());
    assert!(left.alpha() > right.alpha());
    let focal = shape_to_svg(&two_squares(FillStyle::FocalGradient {
        gradient,
        focal_point: Fixed8::from_f32(0.5),
    }));
    assert!(focal.contains("fx=\"8192\""));
    render(&focal)?;
    Ok(())
}

#[test]
fn unassigned_bitmap_does_not_drop_other_fills() -> Result {
    let swf = movie(&[])?;
    let library = BitmapLibrary::new(&swf);
    for is_repeating in [true, false] {
        let shape = two_squares(FillStyle::Bitmap {
            id: u16::MAX,
            is_smoothed: false,
            is_repeating,
            matrix: Matrix::IDENTITY,
        });
        let pixels = render(&shape_to_svg_with_bitmaps(&shape, &library)?)?;
        assert_eq!(pixels.pixel(5, 5).ok_or("solid fill")?.red(), 255);
        assert_eq!(pixels.pixel(15, 5).ok_or("empty fill")?.alpha(), 0);
    }
    Ok(())
}

#[test]
fn tiled_and_clipped_bitmap_fills_have_different_bounds() -> Result {
    let mut bitmap = vec![4, 0, 5, 1, 0, 1, 0];
    bitmap.extend(compressed(&[255, 0, 0, 255])?);
    let swf = movie(&[(36, bitmap)])?;
    let library = BitmapLibrary::new(&swf);
    for tiled in [true, false] {
        let shape = two_squares(FillStyle::Bitmap {
            id: 4,
            is_smoothed: false,
            is_repeating: tiled,
            matrix: Matrix {
                a: Fixed16::from_f64(100.),
                d: Fixed16::from_f64(200.),
                tx: Twips::new(200),
                ..Matrix::IDENTITY
            },
        });
        let svg = shape_to_svg_with_bitmaps(&shape, &library)?;
        assert!(svg.contains("data:image/png;base64,"));
        let pixels = render(&svg)?;
        assert_eq!(pixels.pixel(12, 5).ok_or("bitmap")?.blue(), 255);
        assert_eq!(
            pixels.pixel(17, 5).ok_or("repeat")?.blue(),
            if tiled { 255 } else { 0 }
        );
    }
    Ok(())
}
