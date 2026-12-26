//! The stored bytes one media row owns.
//!
//! `Module::deleteMediaFiles` listens on `Omeka\Entity\Media`
//! `entity.remove.post` and deletes `original/<filename>` when the media has an
//! original, then `<type>/<storage_id>.jpg` for every thumbnail type when it
//! has thumbnails (`application/Module.php:323`). The port deletes the bytes
//! before the row, so a filesystem failure answers 500 with the row intact
//! rather than leaving bytes behind a row that is already gone.
//!
//! It also deletes the access copy, which upstream has no counterpart for: a
//! derivative of the original is not a file a reader keeps once the media is
//! gone.

use omeka_db::rows::MediaRow;
use omeka_media::access::{AccessTarget, copy_path};
use omeka_media::file_render::ThumbnailType;
use omeka_media::iiif_image::tiles_folder;
use omeka_media::store::{Store, StorePrefix, storage_path};

use crate::errors::ApiError;

/// Delete every stored file `row` names. A `None` store means the process
/// carries no file store, so there is nothing to reach.
pub fn delete_media_files(store: Option<&dyn Store>, row: &MediaRow) -> Result<(), ApiError> {
    let Some(store) = store else {
        return Ok(());
    };
    let paths = media_paths(
        row.storage_id.as_deref(),
        row.extension.as_deref(),
        row.has_original,
        row.has_thumbnails,
    );
    for path in paths {
        store.delete(&path).map_err(ApiError::internal)?;
    }
    Ok(())
}

/// Drop every tile made from the picture `storage_id`, after its row is gone or
/// its display file is another one. They are made again when somebody looks, so a
/// store that refuses fails nothing: `romeka media sweep` finds what is left.
pub fn drop_tiles(store: &dyn Store, storage_id: &str) {
    let _ = store.delete_folder(&tiles_folder(storage_id));
}

/// Every storage path a media row may own: its original, its thumbnails, and
/// every access copy target, because the row does not name the one it
/// planned: a delete removes whatever the worker made.
#[must_use]
pub fn media_paths(
    storage_id: Option<&str>,
    extension: Option<&str>,
    has_original: bool,
    has_thumbnails: bool,
) -> Vec<String> {
    let mut paths = Vec::new();
    if has_original && let Some(name) = filename(storage_id, extension) {
        paths.push(storage_path(StorePrefix::Original, &name, None));
    }
    let Some(storage_id) = storage_id else {
        return paths;
    };
    if has_thumbnails {
        for kind in ThumbnailType::ALL {
            paths.push(storage_path(
                StorePrefix::Thumbnail(kind),
                storage_id,
                Some("jpg"),
            ));
        }
    }
    if has_original {
        for target in [
            AccessTarget::Mp4,
            AccessTarget::M4a,
            AccessTarget::Jpeg,
            AccessTarget::Pdf,
        ] {
            paths.push(copy_path(storage_id, target));
        }
    }
    paths
}

/// `Entity\Media::getFilename`: the storage id plus the extension when there is
/// one. The result is the store's file name, so it already carries the
/// extension the storage path would add.
fn filename(storage_id: Option<&str>, extension: Option<&str>) -> Option<String> {
    let storage = storage_id?;
    Some(match extension {
        Some(extension) if !extension.is_empty() => format!("{storage}.{extension}"),
        _ => storage.to_string(),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn the_filename_is_the_storage_id_plus_a_non_empty_extension() {
        assert_eq!(
            filename(Some("abc"), Some("jpg")).as_deref(),
            Some("abc.jpg")
        );
        assert_eq!(filename(Some("abc"), None).as_deref(), Some("abc"));
        assert_eq!(filename(Some("abc"), Some("")).as_deref(), Some("abc"));
        assert_eq!(filename(None, Some("jpg")), None);
    }
}
