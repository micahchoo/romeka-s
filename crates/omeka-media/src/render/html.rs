//! The HTML media renderer (`Media/Renderer/Html.php`).
//!
//! Returns the stored `html` member.
//!
//! `Renderer/Html.php:13` returns `$data['html']` unchanged, trusting the
//! ingester's write-time purification. The renderer purifies it too, so a media
//! row stored before that write path purified, or copied by the migrator, still
//! cannot execute.

use crate::data::MediaData;
use crate::render::{MediaView, RenderOptions, Renderer, View};

/// The HTML renderer.
#[derive(Debug, Clone, Copy, Default)]
pub struct Html;

impl Renderer for Html {
    fn name(&self) -> &str {
        "html"
    }

    /// `Renderer/Html.php:13` returns `$data['html']`; the port passes it
    /// through the purifier again.
    fn render(&self, _view: &View<'_>, media: &MediaView, _options: &RenderOptions) -> String {
        match &media.data {
            MediaData::Html(data) => omeka_core::purify::purify(&data.html),
            _ => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::HtmlData;
    use crate::file_render::FileRendererRegistry;
    use crate::testing::media_view_with_data;

    /// The stored fragment is emitted unchanged, entities and all.
    #[test]
    fn html_renderer_returns_the_stored_fragment() {
        let view = View {
            file_renderers: &FileRendererRegistry::with_defaults(),
        };
        let media = media_view_with_data(MediaData::Html(HtmlData {
            html: "<p>a &amp; b</p>".to_string(),
        }));
        assert_eq!(
            Html.render(&view, &media, &RenderOptions::default()),
            "<p>a &amp; b</p>"
        );
    }

    /// A row whose payload is not HTML renders nothing.
    #[test]
    fn html_renderer_ignores_other_payloads() {
        let view = View {
            file_renderers: &FileRendererRegistry::with_defaults(),
        };
        assert_eq!(
            Html.render(
                &view,
                &media_view_with_data(MediaData::None),
                &RenderOptions::default()
            ),
            ""
        );
    }

    /// A stored fragment that predates the write-time purifier is purified at
    /// render, so a media row cannot execute.
    #[test]
    fn html_renderer_purifies_a_dangerous_stored_fragment() {
        let view = View {
            file_renderers: &FileRendererRegistry::with_defaults(),
        };
        let media = media_view_with_data(MediaData::Html(HtmlData {
            html: "<p>ok</p><script>alert(1)</script>".to_string(),
        }));
        let out = Html.render(&view, &media, &RenderOptions::default());
        assert!(!out.contains("<script"), "{out}");
        assert!(out.contains("<p>ok</p>"), "{out}");
    }
}
