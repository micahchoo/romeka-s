//! What an undo does with each ledger row, decided by reads alone, so the
//! undo and its preview answer the same.
//!
//! An item the import made is judged once with its files ([`Judge::judge_item`]):
//! they go together or stay together. The judge keeps what earlier rows
//! decided, because an item it keeps keeps the sets that hold it. Rows must
//! come in undo order ([`super::units`]).
//!
//! A template or field is in use only by what the undo leaves behind: the
//! judge remembers every row it acts on, so the preview, which deletes
//! nothing, counts the import's own items as gone, as the undo does.

use std::collections::{HashMap, HashSet};

use omeka_db::Backend;
use omeka_db::ids::{ImportId, ItemId, MediaId, ResourceId, TemplateId};
use omeka_db::repos::{ImportTouchRepo, MediaRepo, Presence};
use omeka_db::rows::{
    BeforeImage, ImageMemberships, ImportChange, ImportResourceRow, ImportTarget,
};
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Type};

use super::UndoError;
use super::report::Force;
use super::shown::Shown;
use crate::import::touched::{Own, Touch, resource, touched};

/// What the undo does with one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Verdict {
    /// The resource is gone already.
    Gone,
    /// Something touched it and `force` does not name it.
    Keep(Vec<Touch>),
    /// Restore or delete it; `forced` when it was touched. `modified` is the
    /// resource's as judged: a restore that finds another one keeps the resource,
    /// because something edited it after the judge looked.
    Act {
        forced: bool,
        modified: Option<chrono::NaiveDateTime>,
    },
}

/// What the undo does with an item the import made, and with its files.
pub(super) struct Whole {
    pub item: Verdict,
    /// The files that are in the item, as [`Verdict::Keep`] or [`Verdict::Act`]. When the item goes
    /// they all go.
    pub files: Vec<(ImportResourceRow, Verdict)>,
    /// The files that are gone, or that somebody moved to another item: judge each by itself.
    pub away: Vec<ImportResourceRow>,
}

pub(super) struct Judge<'u, DB: Backend> {
    pub pool: &'u Pool<DB>,
    pub import: ImportId,
    pub force: Force,
    pub own: Own,
    pub images: HashMap<ImportTarget, BeforeImage>,
    /// Items the undo keeps, whose media it keeps too.
    kept_items: HashSet<ItemId>,
    /// Resources the undo restores or deletes before it reaches a template or field.
    leaving_resources: HashSet<ResourceId>,
    /// Templates the undo deletes before it reaches a field.
    leaving_templates: HashSet<TemplateId>,
    shown: Shown,
}

impl<'u, DB> Judge<'u, DB>
where
    DB: Backend,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> bool: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> f64: Decode<'x, DB> + Type<DB>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Vec<u8>: Decode<'x, DB> + Type<DB>,
    for<'x> Option<Vec<u8>>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
{
    pub fn new(
        pool: &'u Pool<DB>,
        import: ImportId,
        force: Force,
        rows: &[ImportResourceRow],
        images: HashMap<ImportTarget, BeforeImage>,
    ) -> Self {
        Self {
            pool,
            import,
            force,
            own: Own::from_rows(rows),
            images,
            kept_items: HashSet::new(),
            leaving_resources: HashSet::new(),
            leaving_templates: HashSet::new(),
            shown: Shown::default(),
        }
    }

    pub async fn judge(&mut self, row: &ImportResourceRow) -> Result<Verdict, UndoError> {
        let target = row.target;
        let reads = ImportTouchRepo::<DB>::new(self.pool);
        let Presence::Here { modified } = reads.presence(target).await? else {
            return Ok(Verdict::Gone);
        };
        let touches = match target {
            ImportTarget::ResourceTemplate(id) => {
                let users = reads.template_users(id).await?;
                self.in_use(
                    users
                        .iter()
                        .any(|user| !self.leaving_resources.contains(user)),
                )
            }
            ImportTarget::Property(id) => {
                let users = reads.property_users(id).await?;
                self.in_use(
                    users
                        .resources
                        .iter()
                        .any(|user| !self.leaving_resources.contains(user))
                        || users
                            .templates
                            .iter()
                            .any(|user| !self.leaving_templates.contains(user)),
                )
            }
            ImportTarget::Media(media) if row.change == ImportChange::Created => {
                let Some(media) = MediaRepo::<DB>::new(self.pool).get(media).await? else {
                    return Ok(Verdict::Gone);
                };
                let mut touches = self.read_touched(row, modified).await?;
                if self.kept_items.contains(&media.item_id) {
                    touches.push(Touch::ItemKept);
                }
                touches
            }
            ImportTarget::ItemSet(set) if row.change == ImportChange::Created => {
                let mut touches = self.read_touched(row, modified).await?;
                let holds_kept = reads
                    .set_members(set)
                    .await?
                    .iter()
                    .any(|member| self.kept_items.contains(&ItemId(member.resource.0)));
                if holds_kept {
                    touches.push(Touch::MemberKept);
                }
                touches
            }
            _ => self.read_touched(row, modified).await?,
        };
        Ok(self.decide(target, modified, touches))
    }

    fn decide(
        &mut self,
        target: ImportTarget,
        modified: Option<chrono::NaiveDateTime>,
        touches: Vec<Touch>,
    ) -> Verdict {
        let forced = !touches.is_empty();
        if forced && !self.force.covers(target) {
            self.stays(target);
            return Verdict::Keep(touches);
        }
        self.leaves(target);
        Verdict::Act { forced, modified }
    }

    /// Judge an item the import made with `files`, the media the import made in it. What touched one
    /// of them keeps the item, and so all of them. `force` on the item covers its files; on one file
    /// it takes that file out of the question.
    pub async fn judge_item(
        &mut self,
        row: &ImportResourceRow,
        files: &[ImportResourceRow],
    ) -> Result<Whole, UndoError> {
        let reads = ImportTouchRepo::<DB>::new(self.pool);
        let (ImportTarget::Item(item), Presence::Here { modified }) =
            (row.target, reads.presence(row.target).await?)
        else {
            return Ok(Whole {
                item: Verdict::Gone,
                files: Vec::new(),
                away: files.to_vec(),
            });
        };
        let mut others: HashSet<MediaId> = reads.media_of(item).await?.into_iter().collect();
        let mut touches = self.read_touched(row, modified).await?;
        let mut here = Vec::new();
        let mut away = Vec::new();
        for file in files {
            let inside = matches!(file.target, ImportTarget::Media(id) if others.remove(&id));
            match reads.presence(file.target).await? {
                Presence::Here { modified } if inside => {
                    let own = self.read_touched(file, modified).await?;
                    if !self.force.covers(file.target) {
                        add(&mut touches, &own);
                    }
                    here.push((file.clone(), modified, own));
                }
                _ => away.push(file.clone()),
            }
        }
        // The import made these too, in another item: somebody moved them here.
        if !others.is_empty() {
            add(&mut touches, &[Touch::MediaAdded]);
        }
        let item = self.decide(row.target, modified, touches);
        let stays = matches!(item, Verdict::Keep(_));
        let files = here
            .into_iter()
            .map(|(file, modified, mut own)| {
                let verdict = if stays {
                    own.push(Touch::ItemKept);
                    self.decide(file.target, modified, own)
                } else {
                    self.leaves(file.target);
                    let forced = !own.is_empty();
                    Verdict::Act { forced, modified }
                };
                (file, verdict)
            })
            .collect();
        Ok(Whole { item, files, away })
    }

    /// The undo leaves `target` in place, whatever it was judged before.
    pub fn stays(&mut self, target: ImportTarget) {
        if let ImportTarget::Item(item) = target {
            self.kept_items.insert(item);
        }
        if let Some(id) = resource(target) {
            self.leaving_resources.remove(&id);
        }
        if let ImportTarget::ResourceTemplate(id) = target {
            self.leaving_templates.remove(&id);
        }
    }

    fn in_use(&self, used: bool) -> Vec<Touch> {
        if used { vec![Touch::InUse] } else { Vec::new() }
    }

    fn leaves(&mut self, target: ImportTarget) {
        if let Some(id) = resource(target) {
            self.leaving_resources.insert(id);
        }
        if let ImportTarget::ResourceTemplate(id) = target {
            self.leaving_templates.insert(id);
        }
    }

    async fn read_touched(
        &mut self,
        row: &ImportResourceRow,
        modified: Option<chrono::NaiveDateTime>,
    ) -> Result<Vec<Touch>, UndoError> {
        let before = match self.images.get(&row.target).map(|image| &image.memberships) {
            Some(ImageMemberships::Item { media_order, .. }) => media_order.as_slice(),
            _ => &[],
        };
        let mut touches = touched(self.pool, self.import, row, modified, &self.own, before).await?;
        if row.change == ImportChange::Created && self.shown.shows(self.pool, row.target).await? {
            touches.push(Touch::OnPage);
        }
        Ok(touches)
    }
}

fn add(touches: &mut Vec<Touch>, more: &[Touch]) {
    for touch in more {
        if !touches.contains(touch) {
            touches.push(*touch);
        }
    }
}
