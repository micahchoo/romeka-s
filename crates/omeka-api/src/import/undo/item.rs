//! The undo of an item the import made. Its files go with it or stay with it.

use omeka_db::Backend;
use omeka_db::repos::ImportTouchRepo;
use omeka_db::rows::ImportResourceRow;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Type};

use super::judge::Verdict;
use super::report::Named;
use super::{Outcome, Removed, Undo, UndoError};

impl<DB> Undo<'_, DB>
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
    /// Deal with an item the import made and its files. They go in one transaction, so nobody finds
    /// the item with some of its files.
    pub(super) async fn item(
        &mut self,
        row: &ImportResourceRow,
        files: &[ImportResourceRow],
    ) -> Result<(), UndoError> {
        let away = loop {
            // Before the judge reads, so that no change falls between the two.
            let seen = ImportTouchRepo::<DB>::new(self.pool)
                .seen(row.target)
                .await?;
            let whole = self.judge.judge_item(row, files).await?;
            match whole.item {
                Verdict::Gone => {
                    self.forget(&[row.target]).await?;
                    self.count(row, Outcome::Skipped);
                }
                Verdict::Keep(touches) => {
                    for (file, verdict) in whole.files {
                        self.file_of_kept(&file, verdict).await?;
                    }
                    self.count(row, Outcome::Kept(touches));
                }
                Verdict::Act { forced, .. } => {
                    match self.remove(row.target, Some(&seen)).await? {
                        Removed::Removed => {}
                        // Judged again: with the change, or as gone.
                        Removed::Changed | Removed::AlreadyGone => continue,
                    }
                    let all = whole.files.iter().map(|(file, verdict)| {
                        (file, matches!(verdict, Verdict::Act { forced: true, .. }))
                    });
                    let gone: Vec<_> = all.chain([(row, forced)]).collect();
                    let targets: Vec<_> = gone.iter().map(|(row, _)| row.target).collect();
                    self.forget(&targets).await?;
                    for (row, forced) in gone {
                        if forced {
                            self.report.forced.push(Named::of(row.target));
                        }
                        self.count(row, Outcome::Removed);
                    }
                }
            }
            break whole.away;
        };
        for row in &away {
            self.one(row).await?;
        }
        Ok(())
    }

    /// Keep a file with its item, or remove it alone when `force` names it.
    async fn file_of_kept(
        &mut self,
        file: &ImportResourceRow,
        verdict: Verdict,
    ) -> Result<(), UndoError> {
        if let Verdict::Keep(touches) = verdict {
            self.count(file, Outcome::Kept(touches));
            return Ok(());
        }
        self.report.forced.push(Named::of(file.target));
        let outcome = match self.remove(file.target, None).await? {
            Removed::AlreadyGone => Outcome::Skipped,
            Removed::Removed | Removed::Changed => Outcome::Removed,
        };
        self.forget(&[file.target]).await?;
        self.count(file, outcome);
        Ok(())
    }
}
