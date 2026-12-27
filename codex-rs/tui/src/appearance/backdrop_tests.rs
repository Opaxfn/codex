use super::*;
use image::Rgba;
use image::RgbaImage;
use pretty_assertions::assert_eq;

#[test]
fn image_fills_the_window_shape_and_is_translucent() {
    let image =
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(400, 400, Rgba([255, 255, 255, 255])));
    let wanted = Request {
        path: PathBuf::new(),
        opacity: 0.5,
        cells: Size::new(100, 25),
    };
    for (pixels, size) in [(None, (400, 200)), (Some((1000, 250)), (400, 100))] {
        let png = fit(&image, &wanted, pixels).expect("fit");
        let fitted = image::load_from_memory(&png).expect("png").to_rgba8();
        assert_eq!(fitted.dimensions(), size);
        assert_eq!(fitted.get_pixel(0, 0), &Rgba([255, 255, 255, 128]));
    }
}

#[test]
fn large_images_are_sent_in_chunks() {
    let command = send_image(&vec![7; 9000]);
    let chunks = command
        .split("\x1b\\")
        .filter(|chunk| !chunk.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(chunks.len(), 4);
    assert!(chunks[0].starts_with("\x1b_Ga=d"));
    assert!(chunks[1].starts_with("\x1b_Ga=t,t=d,f=100,i=29747,q=2,m=1;"));
    assert!(chunks[2].starts_with("\x1b_Gm=1,q=2;"));
    assert!(chunks[3].starts_with("\x1b_Gm=0,q=2;"));
}

#[test]
fn unset_colors_return_to_the_terminal() {
    assert_eq!(color_commands((None, None, None)), RESET_COLORS);
    let commands = color_commands((None, Some((27, 40, 33)), None));
    assert!(commands.ends_with("\x1b]11;#1b2821\x1b\\"));
}
