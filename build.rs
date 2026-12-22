use image::{
    ExtendedColorType, RgbaImage,
    codecs::ico::{IcoEncoder, IcoFrame},
    imageops::{FilterType, resize},
};
use resvg::{tiny_skia, usvg};
use std::{
    env,
    fs::File,
    path::{Path, PathBuf},
};

fn write_windows_icon(out: &Path) {
    // Slint and Windows use the same artwork, including the background and the globe.
    let svg = usvg::Tree::from_data(include_bytes!("ui/icons/globe.svg"), &Default::default())
        .expect("parse LangTap icon");
    let mut frames = Vec::new();
    for size in [16, 20, 24, 28, 32, 40, 48, 56, 64, 96, 128, 256] {
        let side = size * 4;
        let scale = side as f32 / svg.size().width();
        let mut canvas = tiny_skia::Pixmap::new(side, side).unwrap();
        resvg::render(
            &svg,
            tiny_skia::Transform::from_scale(scale, scale),
            &mut canvas.as_mut(),
        );
        let raster = RgbaImage::from_raw(side, side, canvas.take()).unwrap();
        // Keep premultiplied alpha through resampling to avoid halos on the corners.
        let scaled = resize(&raster, size, size, FilterType::Lanczos3);
        let dimensions = tiny_skia::IntSize::from_wh(size, size).unwrap();
        let png = tiny_skia::Pixmap::from_vec(scaled.into_raw(), dimensions)
            .unwrap()
            .encode_png()
            .unwrap();
        frames.push(IcoFrame::with_encoded(png, size, size, ExtendedColorType::Rgba8).unwrap());
    }
    let file = File::create(out.join("app.ico")).unwrap();
    IcoEncoder::new(file).encode_images(&frames).unwrap();
}

fn main() {
    slint_build::compile("ui/SettingsWindow.slint").expect("compile LangTap settings");
    for file in ["res/app.rc", "ui/icons/globe.svg", "res/app.manifest"] {
        println!("cargo:rerun-if-changed={file}");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    write_windows_icon(&out);
    let icons = embed_resource::ParamsIncludeDirs([out]);
    embed_resource::compile("res/app.rc", icons)
        .manifest_required()
        .unwrap();
}
