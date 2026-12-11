//! The Now Playing screen's large cover cache.

use sloppy_library::covers::{LARGE_SIZE, large_cover};

#[test]
fn large_cover_is_made_once_and_kept_small_enough() {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    let thumbs = dir.path().join("thumbs");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::create_dir_all(&thumbs).unwrap();
    let cover = music.join("cover.png");
    image::RgbImage::from_pixel(1500, 1500, image::Rgb([10, 120, 200]))
        .save(&cover)
        .unwrap();
    let thumb = thumbs.join("0123456789abcdef.jpg");
    let track = music.join("01 - Song.flac");

    let made = large_cover(&thumb, Some(&cover), &track).unwrap();
    assert_eq!(made, thumbs.join("large").join("0123456789abcdef.jpg"));
    let img = image::open(&made).unwrap();
    assert_eq!((img.width(), img.height()), (LARGE_SIZE, LARGE_SIZE));
    // The music folder is only read.
    assert_eq!(std::fs::read_dir(&music).unwrap().count(), 1);

    // Found again without reading the cover.
    std::fs::remove_file(&cover).unwrap();
    assert_eq!(large_cover(&thumb, Some(&cover), &track), Some(made));
}

#[test]
fn no_cover_means_no_large_cover() {
    let dir = tempfile::tempdir().unwrap();
    let thumb = dir.path().join("thumbs").join("x.jpg");
    let track = dir.path().join("missing.flac");
    assert_eq!(large_cover(&thumb, None, &track), None);
}
