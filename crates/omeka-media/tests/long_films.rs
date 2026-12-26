//! Whether a long film needs a copy. Its index grows with its length, and past a megabyte it no
//! longer fits in the ends of the file that a decision reads.
//!
//! The films are made here: 64x64 at 500 pictures a second, repeated without encoding again, so a
//! film with the index of a long one takes about a second to make.
#![allow(clippy::unwrap_used)]

use std::io::{Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use omeka_media::access::{Access, AccessTarget, OriginalReader, StoredFile, facts};
use omeka_media::sample;
use omeka_media::store::{Access as UrlAccess, FileStore, ListedFile, Store, StoreError};
use omeka_media::tool::Tools;

const FILM: &str = "original/film.mp4";
const MIB: u64 = 1024 * 1024;
const PLAYS: Option<Access> = Some(Access::Original(OriginalReader::Browser));

/// A file store that notes each range read from it.
#[derive(Debug)]
struct Counting {
    inner: FileStore,
    ranges: Mutex<Vec<Range<u64>>>,
}

impl Counting {
    fn new(dir: &Path) -> Self {
        let inner = FileStore::new(dir, "/files");
        inner.put(b"", FILM, None).unwrap();
        Self {
            inner,
            ranges: Mutex::new(Vec::new()),
        }
    }

    /// Store a film of `parts`. A gap is a hole, so a large film takes no room.
    fn film(&self, parts: &[Part<'_>]) {
        let path = self.inner.local_path(FILM).unwrap();
        let mut file = std::fs::File::create(path).unwrap();
        let mut at = 0;
        for part in parts {
            match part {
                Part::Bytes(bytes) => {
                    file.write_all(bytes).unwrap();
                    at += bytes.len() as u64;
                }
                Part::Gap(length) => {
                    at += length;
                    file.seek(SeekFrom::Start(at)).unwrap();
                }
            }
        }
        file.set_len(at).unwrap();
        self.ranges.lock().unwrap().clear();
    }

    /// The decision for the stored film.
    fn decide(&self, media_type: &str) -> Option<Access> {
        Access::of(&facts(
            self,
            Tools::on_path(),
            &StoredFile {
                storage_path: FILM,
                media_type: Some(media_type),
                extension: Some("mp4"),
                size: None,
            },
        ))
    }

    /// The ranges a sample of the stored film reads.
    fn sampled(&self) -> Vec<Range<u64>> {
        self.ranges.lock().unwrap().clear();
        sample::stored(self, FILM, None, Some("mp4")).unwrap();
        self.ranges.lock().unwrap().clone()
    }
}

impl Store for Counting {
    fn put(&self, bytes: &[u8], path: &str, media_type: Option<&str>) -> Result<(), StoreError> {
        self.inner.put(bytes, path, media_type)
    }
    fn put_stream(
        &self,
        reader: &mut dyn std::io::Read,
        size_hint: Option<u64>,
        path: &str,
        media_type: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.inner.put_stream(reader, size_hint, path, media_type)
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, StoreError> {
        self.inner.read(path)
    }
    fn read_range(&self, path: &str, range: Range<u64>) -> Result<Vec<u8>, StoreError> {
        self.ranges.lock().unwrap().push(range.clone());
        self.inner.read_range(path, range)
    }
    fn delete(&self, path: &str) -> Result<bool, StoreError> {
        self.inner.delete(path)
    }
    fn exists(&self, path: &str) -> Result<bool, StoreError> {
        self.inner.exists(path)
    }
    fn size(&self, path: &str) -> Result<Option<u64>, StoreError> {
        self.inner.size(path)
    }
    fn list(&self, prefix: &str) -> Result<Vec<ListedFile>, StoreError> {
        self.inner.list(prefix)
    }
    fn list_folders(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.inner.list_folders(prefix)
    }
    fn delete_folder(&self, folder: &str) -> Result<(), StoreError> {
        self.inner.delete_folder(folder)
    }
    fn url(&self, path: &str, access: UrlAccess) -> String {
        self.inner.url(path, access)
    }
}

#[derive(Clone, Copy)]
enum Part<'a> {
    Bytes(&'a [u8]),
    Gap(u64),
}

/// A box header that states its size in 32 bits.
fn short(kind: &[u8; 4], size: u32) -> Vec<u8> {
    [&size.to_be_bytes()[..], kind].concat()
}

/// A box header that states its size in 64 bits.
fn long(kind: &[u8; 4], size: u64) -> Vec<u8> {
    [&short(kind, 1)[..], &size.to_be_bytes()].concat()
}

fn ffmpeg(args: &[&str]) {
    let done = Command::new(Tools::on_path().ffmpeg().unwrap())
        .args(["-nostdin", "-y", "-v", "error", "-threads", "2"])
        .args(args)
        .status()
        .unwrap();
    assert!(done.success(), "{args:?}");
}

/// Whether this machine can make and read a film.
fn has_tools() -> bool {
    let tools = Tools::on_path();
    let here = tools.ffmpeg().is_some() && tools.ffprobe().is_some();
    if !here {
        eprintln!("skipping: no ffmpeg or ffprobe on PATH");
    }
    here
}

/// The bytes of a film of 300,000 pictures with sound as `sound` makes it. `front` puts the index
/// before the pictures.
fn film(dir: &Path, name: &str, sound: &[&str], front: bool) -> Vec<u8> {
    let part = dir.join(format!("part-{name}"));
    let whole = dir.join(name);
    let (part, out) = (part.to_str().unwrap(), whole.to_str().unwrap());
    let pictures = "testsrc=size=64x64:rate=500";
    let tone = "sine=sample_rate=48000";
    let mut args = vec!["-f", "lavfi", "-i", pictures, "-f", "lavfi", "-i", tone];
    args.extend(["-t", "20", "-c:v", "libx264", "-preset", "ultrafast"]);
    args.extend(["-pix_fmt", "yuv420p"]);
    args.extend(sound);
    args.push(part);
    ffmpeg(&args);
    let mut args = vec!["-stream_loop", "29", "-i", part, "-c", "copy"];
    if front {
        args.extend(["-movflags", "+faststart"]);
    }
    args.push(out);
    ffmpeg(&args);
    std::fs::read(whole).unwrap()
}

/// Where the index starts.
fn index_of(film: &[u8]) -> usize {
    let mut at = 0;
    while &film[at + 4..at + 8] != b"moov" {
        let size = u32::from_be_bytes(film[at..at + 4].try_into().unwrap());
        assert!(size >= 8, "a short film states its sizes in 32 bits");
        at += size as usize;
    }
    at
}

/// The sound track lies behind the pictures' in the index. With the index in front it fell between
/// the two ends, and the film passed as one a browser plays.
#[test]
fn a_long_film_whose_sound_no_browser_plays_gets_a_copy() {
    if !has_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Counting::new(dir.path());
    let film = film(dir.path(), "pcm.mov", &["-c:a", "pcm_s16le"], true);
    let index = index_of(&film);
    assert!((index as u64) < MIB, "the index is in front");
    store.film(&[Part::Bytes(&film)]);
    assert!(
        matches!(
            store.decide("video/quicktime"),
            Some(Access::Copy {
                target: AccessTarget::Mp4,
                ..
            })
        ),
        "the sound is read"
    );
}

/// One film with its index at the end, as a camera writes it, and what can stand around the index.
#[test]
fn a_long_film_that_browsers_play_stays_as_it_is() {
    if !has_tools() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Counting::new(dir.path());
    let film = film(dir.path(), "aac.mp4", &["-c:a", "aac", "-ac", "1"], false);
    let (pictures, index) = film.split_at(index_of(&film));
    assert!(index.len() as u64 > MIB, "the index passes the tail");

    store.film(&[Part::Bytes(&film)]);
    assert_eq!(store.decide("video/mp4"), PLAYS, "the index at the end");

    let free = short(b"free", 2 << 20);
    store.film(&[
        Part::Bytes(pictures),
        Part::Bytes(&free),
        Part::Gap((2 << 20) - 8),
        Part::Bytes(index),
    ]);
    assert_eq!(store.decide("video/mp4"), PLAYS, "a box before the index");

    let free = long(b"free", 3 << 30);
    store.film(&[
        Part::Bytes(pictures),
        Part::Bytes(&free),
        Part::Gap((3 << 30) - 16),
        Part::Bytes(index),
    ]);
    assert_eq!(store.decide("video/mp4"), PLAYS, "a film over 2 GiB");

    let second = short(b"moov", 8);
    store.film(&[Part::Bytes(&film), Part::Bytes(&second)]);
    assert_eq!(store.decide("video/mp4"), PLAYS, "the first of two indexes");

    let mut last = index.to_vec();
    last[..4].fill(0);
    store.film(&[Part::Bytes(pictures), Part::Bytes(&last)]);
    assert_eq!(store.decide("video/mp4"), PLAYS, "size 0: to the end");

    store.film(&[
        Part::Bytes(pictures),
        Part::Bytes(&index[..index.len() / 2]),
    ]);
    assert_ne!(store.decide("video/mp4"), PLAYS, "a film cut short");
}

/// The index of a hostile or a damaged film is not found. The walk ends, and the answer is that
/// the film is not known, which asks for a copy.
#[test]
fn a_film_with_false_sizes_is_an_unknown_film() {
    let dir = tempfile::tempdir().unwrap();
    let store = Counting::new(dir.path());
    let start = [short(b"ftyp", 16), vec![0; 8]].concat();
    let boxes = [
        ("zero", long(b"mdat", 0)),
        ("under a header", short(b"free", 7)),
        ("one past the end", long(b"mdat", (4 << 20) + 1)),
        ("wraps to the start", long(b"mdat", u64::MAX - 15)),
        ("the largest", long(b"mdat", u64::MAX)),
        ("the largest index", long(b"moov", u64::MAX)),
        ("an index over the limit", long(b"moov", 65 << 20)),
    ];
    for (name, header) in &boxes {
        let gap = if name.ends_with("limit") { 65 } else { 4 } << 20;
        store.film(&[
            Part::Bytes(&start),
            Part::Bytes(header),
            Part::Gap(gap - header.len() as u64),
        ]);
        assert_eq!(store.sampled().len(), 2, "{name}: only the two ends");
        if has_tools() {
            assert_ne!(store.decide("video/mp4"), PLAYS, "{name}");
        }
    }
}

/// Each read of a range is a request to an object store.
#[test]
fn the_index_costs_few_reads_of_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = Counting::new(dir.path());
    let index = short(b"moov", 3 << 20);
    let (name, gap) = (Part::Bytes(&index), Part::Gap((3 << 20) - 8));

    let mdat = short(b"mdat", 8 << 20);
    store.film(&[Part::Bytes(&mdat), Part::Gap((8 << 20) - 8), name, gap]);
    assert_eq!(
        store.sampled(),
        [
            0..MIB,
            10 * MIB..11 * MIB,
            8 * MIB..8 * MIB + 16,
            8 * MIB..11 * MIB
        ],
        "the ends, the header of the index, the index"
    );

    // An index the ends hold, as in a short film, costs nothing more.
    let small = short(b"moov", 1000);
    store.film(&[
        Part::Bytes(&mdat),
        Part::Gap((8 << 20) - 8),
        Part::Bytes(&small),
        Part::Gap(992),
    ]);
    assert_eq!(store.sampled().len(), 2);

    // Boxes in the ends are read from the sample: 100,000 of them ask the store for nothing.
    let many = short(b"free", 8).repeat(100_000);
    store.film(&[
        Part::Bytes(&many),
        Part::Bytes(&mdat),
        Part::Gap((8 << 20) - 8),
    ]);
    assert_eq!(store.sampled().len(), 2);

    // Boxes in the middle are not followed for ever.
    let many = short(b"free", 16);
    let mut parts = vec![Part::Bytes(&mdat), Part::Gap((8 << 20) - 8)];
    for _ in 0..100_000 {
        parts.extend([Part::Bytes(&many), Part::Gap(8)]);
    }
    parts.extend([name, gap]);
    store.film(&parts);
    assert_eq!(store.sampled().len(), 2 + 32);
}
