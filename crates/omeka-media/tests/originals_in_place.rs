//! A command reads an original of a disk store where it is. A copy would take the size of the
//! film again, and in a container the temporary folder is often memory.
//!
//! The kernel counts what this process writes in `/proc/self/io`; this binary holds one test, so
//! nothing else writes meanwhile.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use omeka_media::access::AccessTarget;
use omeka_media::access_master::{MasterSource, make_master};
use omeka_media::av_probe::probe_stored;
use omeka_media::derivative::{DerivativeWork, PreviewSource, make_preview};
use omeka_media::store::{FileStore, Store};
use omeka_media::tool::Tools;
use omeka_media::transcode::{Transcode, TranscodeSource, TranscodeWork, thumbnails_from_copy};

const MIB: u64 = 1024 * 1024;
const LARGE: u64 = 64 * MIB;

fn written() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").unwrap();
    let line = io.lines().find_map(|line| line.strip_prefix("wchar: "));
    line.unwrap().parse().unwrap()
}

/// Store `name` from the corpus as `original/<id>`, made [`LARGE`] by bytes the format skips.
fn store_large(root: &Path, name: &str, to: &str) {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/media-kinds");
    let mut bytes = std::fs::read(corpus.join(name)).unwrap();
    if to.ends_with(".mp4") {
        let rest = LARGE - bytes.len() as u64;
        bytes.extend_from_slice(&u32::try_from(rest).unwrap().to_be_bytes());
        bytes.extend_from_slice(b"free");
    }
    let path = root.join(to);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::fs::File::create(path).unwrap();
    file.write_all(&bytes).unwrap();
    file.set_len(LARGE).unwrap();
}

#[test]
fn a_command_reads_an_original_on_disk_without_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(FileStore::new(dir.path(), "/files"));
    let tools = Tools::on_path();
    store_large(dir.path(), "video.mp4", "original/film.mp4");
    store_large(dir.path(), "video.mp4", "access/other.mp4");
    store_large(dir.path(), "image.nef", "original/photo.nef");
    let made = |what: &str, work: &dyn Fn() -> bool| {
        let before = written();
        assert!(work(), "{what} was not made");
        let bytes = written() - before;
        assert!(bytes < LARGE / 4, "{what} wrote {bytes} bytes");
    };

    made("the poster", &|| {
        let source = PreviewSource {
            storage_id: "film".to_string(),
            extension: Some("mp4".to_string()),
            media_type: Some("video/mp4".to_string()),
            has_original: true,
        };
        let work = make_preview(store.as_ref(), &source, false);
        matches!(work, DerivativeWork::Ready { made: true, .. })
    });
    made("the duration", &|| {
        probe_stored(store.as_ref(), tools, "original/film.mp4", Some("mp4")).is_some()
    });
    made("the playable copy", &|| {
        let source = TranscodeSource {
            storage_id: "film".to_string(),
            extension: Some("mp4".to_string()),
            media_type: Some("video/mp4".to_string()),
            has_original: true,
        };
        let run = Transcode::start(Arc::clone(&store), tools.clone(), source, AccessTarget::Mp4);
        matches!(run.unwrap().finish(), TranscodeWork::Ready { .. })
    });
    made("the poster of a copy", &|| {
        thumbnails_from_copy(
            store.as_ref(),
            "other",
            "access/other.mp4",
            AccessTarget::Mp4,
        )
    });
    made("the picture of a raw photo", &|| {
        let source = MasterSource {
            storage_id: "photo".to_string(),
            extension: Some("nef".to_string()),
            media_type: Some("image/x-nikon-nef".to_string()),
            has_original: true,
            size: Some(LARGE),
        };
        let work = make_master(store.as_ref(), tools, &source);
        matches!(work, omeka_media::access_master::MasterWork::Ready { .. })
    });
}
