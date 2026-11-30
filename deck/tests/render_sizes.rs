//! Image sizes per model: every key, strip and info bar must be the size the hardware expects,
//! and the bytes the crate encodes must decode back to that size.

mod common;

use elgato_streamdeck::images::convert_image;
use elgato_streamdeck::info::Kind;
use gato_deck::model::{Layout, KINDS};
use gato_deck::render::{KeyVisual, Palette, Renderer, Rgb, SegmentVisual};
use image::{DynamicImage, GenericImageView};

fn visual() -> KeyVisual {
    KeyVisual {
        bg: Rgb([20, 30, 40]),
        fg: Rgb([250, 250, 250]),
        center: Some("70".into()),
        lines: vec!["Bright".into()],
        ..KeyVisual::default()
    }
}

#[test]
fn key_images_are_the_model_key_size() {
    let renderer = Renderer::new();
    let renderer_no_font = Renderer::without_font();
    for (name, kind) in KINDS {
        let layout = Layout::of(*kind);
        if layout.keys == 0 {
            assert_eq!(layout.key_px, 0, "{name} has no display");
            continue;
        }
        let expected = match *kind {
            Kind::Mk2
            | Kind::Mk2Scissor
            | Kind::OriginalV2
            | Kind::Mk2Module
            | Kind::Mk2ModuleScissor => 72,
            Kind::Xl | Kind::XlV2 | Kind::XlV2Module | Kind::Neo => 96,
            Kind::Mini | Kind::MiniMk2 | Kind::MiniDiscord | Kind::MiniMk2Module => 80,
            Kind::Plus | Kind::PlusXl => 120,
            Kind::Original => 72,
            Kind::Pedal => 0,
        };
        assert_eq!(layout.key_px, expected, "{name} key size");
        for r in [&renderer, &renderer_no_font] {
            let frames = r.key_frames(layout.key_px, &visual());
            assert_eq!(frames.len(), 1, "{name}: static key has one frame");
            assert_eq!(
                frames[0].0.dimensions(),
                (expected, expected),
                "{name} rendered key"
            );
        }
        // What the crate sends to the device decodes to the same size.
        let encoded = convert_image(
            *kind,
            DynamicImage::ImageRgb8(renderer.key_frames(expected, &visual())[0].0.clone()),
        )
        .unwrap();
        let decoded = image::load_from_memory(&encoded).expect("device bytes decode");
        assert_eq!(
            decoded.dimensions(),
            (expected, expected),
            "{name} device bytes"
        );
    }
}

#[test]
fn lcd_strips_and_info_bars_have_the_model_size() {
    let r = Renderer::new();
    let pal = Palette::default();
    let plus = Layout::of(Kind::Plus).strip.unwrap();
    assert_eq!((plus.w, plus.h, plus.segments), (800, 100, 4));
    let segs = vec![
        SegmentVisual {
            label: Some("Bright".into()),
            value: Some("70".into()),
            ..SegmentVisual::default()
        };
        4
    ];
    assert_eq!(
        r.strip(plus.w, plus.h, &segs, &pal).dimensions(),
        (800, 100)
    );

    let xl = Layout::of(Kind::PlusXl).strip.unwrap();
    assert_eq!((xl.w, xl.h, xl.segments), (1200, 100, 6));
    assert_eq!(
        r.strip(xl.w, xl.h, &vec![SegmentVisual::default(); 6], &pal)
            .dimensions(),
        (1200, 100)
    );

    let (w, h) = Layout::of(Kind::Neo).info_bar.unwrap();
    assert_eq!((w, h), (248, 58));
    assert_eq!(r.info_bar(w, h, "Home", &pal).dimensions(), (248, 58));

    // The LCD bytes the crate writes for the strip decode to the strip's physical size.
    let fmt = Kind::Plus.lcd_image_format().unwrap();
    let data = elgato_streamdeck::images::convert_image_with_format(
        fmt,
        DynamicImage::ImageRgb8(r.strip(800, 100, &segs, &pal)),
    )
    .unwrap();
    assert_eq!(
        image::load_from_memory(&data).unwrap().dimensions(),
        (800, 100)
    );
}

#[test]
fn animated_gif_frames_are_capped_at_15_fps() {
    // A one-frame static icon has no animation; a missing file falls back to the plain key.
    let r = Renderer::without_font();
    let v = KeyVisual {
        icon: Some(gato_deck::render::IconSrc::File {
            path: "/nonexistent.gif".into(),
            mtime: None,
        }),
        ..visual()
    };
    let frames = r.key_frames(72, &v);
    assert_eq!(frames.len(), 1);
    assert!(gato_deck::render::MIN_FRAME_DELAY.as_millis() >= 66);
}

#[test]
fn animated_gif_decodes_to_frames_with_capped_delays() {
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, RgbaImage};
    let dir = common::fresh_tmp("gif");
    let path = dir.join("spin.gif");
    {
        let file = std::fs::File::create(&path).unwrap();
        let mut enc = GifEncoder::new(file);
        // 10 ms per frame asks for 100 fps; the daemon must cap it at 15 fps (66 ms).
        for shade in [0u8, 128, 255] {
            let img = RgbaImage::from_pixel(40, 40, image::Rgba([shade, shade, 0, 255]));
            enc.encode_frame(Frame::from_parts(
                img,
                0,
                0,
                Delay::from_numer_denom_ms(10, 1),
            ))
            .unwrap();
        }
    }
    let r = Renderer::without_font();
    let v = KeyVisual {
        icon: Some(gato_deck::render::IconSrc::File {
            path: path.clone(),
            mtime: None,
        }),
        center: None,
        lines: vec![],
        ..visual()
    };
    let frames = r.key_frames(72, &v);
    assert_eq!(frames.len(), 3);
    for (img, delay) in &frames {
        assert_eq!(img.dimensions(), (72, 72));
        assert!(
            *delay >= std::time::Duration::from_millis(66),
            "frame delay {delay:?} exceeds 15 fps"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn svg_icons_render_to_the_key_size() {
    let dir = common::fresh_tmp("svg");
    let path = dir.join("dot.svg");
    std::fs::write(&path, r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#00ff00"/></svg>"##).unwrap();
    let r = Renderer::without_font();
    let v = KeyVisual {
        icon: Some(gato_deck::render::IconSrc::File {
            path: path.clone(),
            mtime: None,
        }),
        center: None,
        lines: vec![],
        ..visual()
    };
    let frames = r.key_frames(96, &v);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0.dimensions(), (96, 96));
    // The icon is green in the middle of the key.
    assert!(frames[0].0.get_pixel(48, 48).0[1] > 200);
    std::fs::remove_dir_all(&dir).ok();
}
