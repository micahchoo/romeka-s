//! One table row per row of the annotation design's per-kind table (section 7).
//!
//! Each row states what the media is, what a selector may point at, and what
//! its canvas paints: an image service, a PDF's first page, sound, video, or
//! nothing.

use omeka_media::kind::{CanvasBody, KindInput, MediaKind, Surface};

/// The kind of a media row, through the public table.
fn kind(
    renderer: &str,
    ingester: &str,
    media_type: Option<&str>,
    has_thumbnails: bool,
) -> MediaKind {
    MediaKind::of(&KindInput {
        renderer,
        ingester,
        media_type,
        extension: None,
        has_thumbnails,
    })
}

#[test]
fn an_office_document_whose_type_is_its_container_is_named_by_its_extension() {
    let kind = MediaKind::of(&KindInput {
        renderer: "file",
        ingester: "upload",
        media_type: Some("application/zip"),
        extension: Some("odt"),
        has_thumbnails: false,
    });
    assert_eq!(kind, MediaKind::Document);
    assert_eq!(kind.surface(), Surface::Whole);
    assert_eq!(kind.canvas_body(), None);
}

#[test]
fn each_media_row_has_its_kind_surface_and_canvas() {
    for (case, (renderer, ingester, media_type, has_thumbnails), (expected, surface, canvas)) in [
        (
            "a local raster image with derivatives",
            ("file", "upload", Some("image/jpeg"), true),
            (
                MediaKind::LocalImage,
                Surface::Image,
                Some(CanvasBody::Image),
            ),
        ),
        (
            "a remote IIIF image",
            ("iiif", "iiif", Some("image/jpeg"), false),
            (
                MediaKind::IiifImage,
                Surface::Image,
                Some(CanvasBody::Image),
            ),
        ),
        (
            "audio takes time ranges and paints sound",
            ("file", "upload", Some("audio/mpeg"), false),
            (MediaKind::Audio, Surface::Time, Some(CanvasBody::Sound)),
        ),
        (
            "video takes time ranges and paints video",
            ("file", "upload", Some("video/mp4"), false),
            (MediaKind::Video, Surface::Time, Some(CanvasBody::Video)),
        ),
        (
            "a PDF before its first page exists",
            ("file", "upload", Some("application/pdf"), false),
            (MediaKind::Pdf { first_page: false }, Surface::Whole, None),
        ),
        (
            "a PDF paints its first page once it exists",
            ("file", "upload", Some("application/pdf"), true),
            (
                MediaKind::Pdf { first_page: true },
                Surface::Whole,
                Some(CanvasBody::Still),
            ),
        ),
        (
            "a glTF model",
            ("file", "upload", Some("model/gltf-binary"), false),
            (MediaKind::Model3d, Surface::Whole, None),
        ),
        (
            "a glTF model",
            ("file", "upload", Some("model/gltf+json"), false),
            (MediaKind::Model3d, Surface::Whole, None),
        ),
        (
            "a caption file",
            ("file", "upload", Some("text/vtt"), false),
            (MediaKind::Captions, Surface::Whole, None),
        ),
        (
            "a caption file",
            ("file", "upload", Some("application/x-subrip"), false),
            (MediaKind::Captions, Surface::Whole, None),
        ),
        (
            "a YouTube embed",
            ("youtube", "youtube", None, false),
            (MediaKind::Embed, Surface::Whole, None),
        ),
        (
            "an oEmbed",
            ("oembed", "oembed", None, false),
            (MediaKind::Embed, Surface::Whole, None),
        ),
        (
            "an HTML embed",
            ("html", "html", None, false),
            (MediaKind::Embed, Surface::Whole, None),
        ),
        (
            "a remote presentation",
            ("iiif_presentation", "iiif_presentation", None, false),
            (MediaKind::IiifPresentation, Surface::Whole, None),
        ),
        (
            "a Word document",
            ("file", "upload", Some("application/msword"), false),
            (MediaKind::Document, Surface::Whole, None),
        ),
        (
            "a docx document",
            (
                "file",
                "upload",
                Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
                false,
            ),
            (MediaKind::Document, Surface::Whole, None),
        ),
        (
            "an OpenDocument text",
            (
                "file",
                "upload",
                Some("application/vnd.oasis.opendocument.text"),
                false,
            ),
            (MediaKind::Document, Surface::Whole, None),
        ),
        (
            "an archive",
            ("file", "upload", Some("application/zip"), false),
            (MediaKind::OtherFile, Surface::Whole, None),
        ),
        // Its derivatives failed, so it is not a local image.
        (
            "a raster whose derivatives failed",
            ("file", "upload", Some("image/jpeg"), false),
            (MediaKind::OtherFile, Surface::Whole, None),
        ),
        (
            "no renderer and no type",
            ("", "upload", None, false),
            (MediaKind::OtherFile, Surface::Whole, None),
        ),
    ] {
        let kind = kind(renderer, ingester, media_type, has_thumbnails);
        assert_eq!(kind, expected, "{case}: {media_type:?}");
        assert_eq!(kind.surface(), surface, "surface of {case}: {media_type:?}");
        assert_eq!(
            kind.canvas_body(),
            canvas,
            "canvas of {case}: {media_type:?}"
        );
    }
}
