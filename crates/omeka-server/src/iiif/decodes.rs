//! The decodes behind the Image API: one for all the requests that need the same
//! picture now, within a fixed memory budget.
//!
//! A zoom viewer asks for a screen of tiles at once, and every tile is cut from
//! the whole decoded picture. Requests for one picture share the decode that is
//! running or in use. The last of them drops the pixels: nothing is kept, so
//! nothing has to be invalidated when a picture or its visibility changes.
//!
//! A decode waits for its share of [`BUDGET_MIB`] before it reads the file. The
//! renders wait for one of [`RENDERS`] permits of their own, because a large
//! answer takes memory beside the pixels it is cut from. These are two pools on
//! purpose: a request holds its pixels while it waits to render, so with one pool
//! the pixels could take all of it, and every request would wait for memory that
//! only a render can give back. A render never waits for a decode.
//!
//! All waiting is async and has no limit here. The request timeout bounds it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::FutureExt as _;
use futures_util::future::{BoxFuture, Shared, WeakShared};
use omeka_media::iiif_image::{self, DynamicImage, ImageFormat, Plan};
use omeka_media::store::Store;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The memory all decodes and the pixels in use may take together, in MiB. A
/// picture that needs more waits for all of it and runs alone.
const BUDGET_MIB: u32 = 400;

/// How many answers are cut, scaled and encoded at once.
const RENDERS: usize = 3;

const MIB: u64 = 1024 * 1024;

/// A decoded picture, with the part of the budget its pixels take.
struct Pixels {
    image: DynamicImage,
    _held: OwnedSemaphorePermit,
}

/// One decode, `None` when the picture does not decode. Every request that needs
/// it polls the same one ([`Shared`]), so it goes on when the request that
/// started it is dropped, and no longer waits when all are.
type Decode = BoxFuture<'static, Option<Arc<Pixels>>>;

/// The decodes of the process, shared by every request.
pub(crate) struct Decodes {
    store: Arc<dyn Store>,
    /// The decodes in use, by storage path.
    running: Mutex<HashMap<String, WeakShared<Decode>>>,
    budget_mib: u32,
    budget: Arc<Semaphore>,
    renders: Arc<Semaphore>,
}

impl Decodes {
    pub(crate) fn new(store: Arc<dyn Store>) -> Self {
        Self::with_budget(store, BUDGET_MIB)
    }

    fn with_budget(store: Arc<dyn Store>, budget_mib: u32) -> Self {
        Self {
            store,
            running: Mutex::default(),
            budget_mib,
            budget: Arc::new(Semaphore::new(budget_mib as usize)),
            renders: Arc::new(Semaphore::new(RENDERS)),
        }
    }

    /// One answer cut from the picture at `path`, whose decode holds
    /// `decode_bytes` beside the file. `keep` gets the answer once the pixels are
    /// let go, and also when the request is dropped during the render. `None`
    /// when the picture does not decode or the answer does not encode.
    pub(crate) async fn render(
        &self,
        path: &str,
        decode_bytes: u64,
        plan: Plan,
        format: ImageFormat,
        keep: impl FnOnce(&[u8]) + Send + 'static,
    ) -> Option<Vec<u8>> {
        let decode = self.decode(path, decode_bytes);
        let pixels = decode.clone().await?;
        let permit = Arc::clone(&self.renders).acquire_owned().await.ok()?;
        tokio::task::spawn_blocking(move || {
            let bytes = iiif_image::render(&pixels.image, &plan, format).ok();
            // `decode` lives as long as the pixels, so that a request that comes
            // during the render finds them.
            drop((pixels, decode, permit));
            let bytes = bytes?;
            keep(&bytes);
            Some(bytes)
        })
        .await
        .ok()?
    }

    /// The decode of `path` that is in use, or a new one.
    fn decode(&self, path: &str, decode_bytes: u64) -> Shared<Decode> {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(decode) = running.get(path).and_then(WeakShared::upgrade) {
            return decode;
        }
        running.retain(|_, decode| decode.upgrade().is_some());
        let decode = decoded(
            Arc::clone(&self.store),
            Arc::clone(&self.budget),
            self.budget_mib,
            path.to_string(),
            decode_bytes,
        )
        .boxed()
        .shared();
        if let Some(weak) = decode.downgrade() {
            running.insert(path.to_string(), weak);
        }
        decode
    }
}

/// Read and decode `path` within `budget`. The permits move into the blocking
/// thread, which a dropped request does not stop: the memory is given back when
/// it is free and not before.
async fn decoded(
    store: Arc<dyn Store>,
    budget: Arc<Semaphore>,
    budget_mib: u32,
    path: String,
    decode_bytes: u64,
) -> Option<Arc<Pixels>> {
    let mib = move |bytes: u64| {
        u32::try_from(bytes.div_ceil(MIB))
            .unwrap_or(u32::MAX)
            .clamp(1, budget_mib)
    };
    let (sized, sized_path) = (Arc::clone(&store), path.clone());
    // From the store and not the media row: the file may be an access copy.
    let file_bytes = tokio::task::spawn_blocking(move || sized.size(&sized_path))
        .await
        .ok()?
        .ok()??;
    let cost = mib(file_bytes.saturating_add(decode_bytes));
    let mut held = budget.acquire_many_owned(cost).await.ok()?;
    tokio::task::spawn_blocking(move || {
        let image = iiif_image::decode(&store.read(&path).ok()?).ok()?;
        let pixels = mib(image.as_bytes().len() as u64);
        drop(held.split(cost.saturating_sub(pixels) as usize));
        Some(Arc::new(Pixels { image, _held: held }))
    })
    .await
    .ok()?
}

#[cfg(test)]
#[path = "decodes_tests.rs"]
mod tests;
