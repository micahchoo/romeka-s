//! The commands that make previews and copies open the stored original of a disk store. Each must
//! leave its bytes and its time as they are, and put no file beside it.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use omeka_media::access::AccessTarget;
use omeka_media::access_master::{MasterSource, MasterWork, make_master};
use omeka_media::av_probe::probe_stored;
use omeka_media::derivative::{DerivativeWork, PreviewSource, make_preview};
use omeka_media::store::{FileStore, Store};
use omeka_media::tool::Tools;
use omeka_media::transcode::{Transcode, TranscodeSource, TranscodeWork, thumbnails_from_copy};

/// Each file of the store's `original` folder, with its bytes and its time.
fn originals(root: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let entries = std::fs::read_dir(root.join("original")).unwrap();
    let mut files: Vec<_> = entries
        .map(|entry| {
            let path = entry.unwrap().path();
            let time = path.metadata().unwrap().modified().unwrap();
            (path.clone(), std::fs::read(path).unwrap(), time)
        })
        .collect();
    files.sort();
    files
}

#[test]
fn an_original_is_the_same_after_its_previews_and_copies() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(FileStore::new(dir.path(), "/files"));
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/media-kinds");
    let store_as = |id: &str, name: &str| {
        let extension = name.rsplit('.').next().unwrap().to_string();
        let bytes = std::fs::read(corpus.join(name)).unwrap();
        let path = format!("original/{id}.{extension}");
        store.put(&bytes, &path, None).unwrap();
        (path, extension, bytes.len() as u64)
    };
    let same = |what: &str, work: &dyn Fn()| {
        let before = originals(dir.path());
        work();
        assert!(
            before == originals(dir.path()),
            "{what} changed an original"
        );
    };

    // ffmpeg, pdftoppm and exiftool make a still.
    for (name, media_type) in [
        ("video.mp4", "video/mp4"),
        ("image.avif", "image/avif"),
        ("doc.pdf", "application/pdf"),
        ("image.nef", "image/x-nikon-nef"),
    ] {
        let (_, extension, _) = store_as("still", name);
        let source = PreviewSource {
            storage_id: "still".to_string(),
            extension: Some(extension),
            media_type: Some(media_type.to_string()),
            has_original: true,
        };
        same(name, &|| {
            let work = make_preview(store.as_ref(), &source, true);
            let made = matches!(work, DerivativeWork::Ready { made: true, .. });
            assert!(made, "{name}: {work:?}");
        });
    }

    // exiftool, vips and Ghostscript make a full-size picture.
    let master = |name: &str, media_type: &str, tools: &Tools| {
        let (_, extension, size) = store_as("master", name);
        let source = MasterSource {
            storage_id: "master".to_string(),
            extension: Some(extension),
            media_type: Some(media_type.to_string()),
            has_original: true,
            size: Some(size),
        };
        let before = originals(dir.path());
        let work = make_master(store.as_ref(), tools, &source);
        assert!(before == originals(dir.path()), "{name} was changed");
        work
    };
    for (name, media_type) in [
        ("image.nef", "image/x-nikon-nef"),
        ("image-cmyk.tif", "image/tiff"),
        ("image.psd", "image/vnd.adobe.photoshop"),
        ("image.eps", "application/postscript"),
    ] {
        let work = master(name, media_type, Tools::on_path());
        assert!(matches!(work, MasterWork::Ready { .. }), "{name}: {work:?}");
    }
    // The small NEF holds no sensor data, so libraw reads it and may refuse it.
    if let Some(libraw) = Tools::on_path().libraw() {
        master(
            "image.nef",
            "image/x-nikon-nef",
            &Tools::none().with_libraw(libraw),
        );
    }

    // ffmpeg and LibreOffice make a copy, and the copy gives a still.
    for (name, media_type, target) in [
        ("mjpeg.avi", "video/x-msvideo", AccessTarget::Mp4),
        ("audio.flac", "audio/flac", AccessTarget::M4a),
        ("doc.docx", DOCX, AccessTarget::Pdf),
    ] {
        let (path, extension, _) = store_as("copy", name);
        same(name, &|| {
            let source = TranscodeSource {
                storage_id: "copy".to_string(),
                extension: Some(extension.clone()),
                media_type: Some(media_type.to_string()),
                has_original: true,
            };
            let tools = Tools::on_path();
            if target != AccessTarget::Pdf {
                let extent = probe_stored(store.as_ref(), tools, &path, Some(&extension));
                assert!(extent.is_some(), "{name} has a length");
            }
            let run = Transcode::start(Arc::clone(&store), tools.clone(), source, target);
            let TranscodeWork::Ready { .. } = run.unwrap().finish() else {
                panic!("{name} has no copy");
            };
            let copy = format!("access/copy.{}", target.suffix());
            let _ = thumbnails_from_copy(store.as_ref(), "copy", &copy, target);
        });
    }
}

const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
