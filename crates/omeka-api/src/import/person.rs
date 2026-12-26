//! Who an import job acts for, and whether they may still import.
//!
//! A run and an undo have the rights their person has now, not those of the moment they pressed the
//! button: the account is read again after each record, and the job stops when it may no longer
//! import. Deleting an account clears the owner of its jobs, so a job with no owner is not enough to
//! know an operator's by: the command line marks those with [`OPERATOR`] in the job's arguments,
//! which only this program writes.

use omeka_db::ids::UserId;
use omeka_db::repos::{Standing, UserRepo};
use omeka_db::rows::JobRow;
use omeka_db::{Backend, DbError};
use serde_json::Value;
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Type};

use super::catalog_load::Owners;
use crate::auth::Actor;

/// The job argument, `true`, of a job an operator started for nobody.
pub const OPERATOR: &str = "operator";

/// Who an import job acts for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Behind {
    Person(UserId),
    Operator,
    /// It had a person, whose account is gone.
    Nobody,
}

/// Why the person behind a job may no longer do its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Lapsed {
    #[error("the account of the person who started it no longer exists")]
    Gone,
    #[error("the account of the person who started it is no longer active")]
    Inactive,
    #[error("the person who started it is no longer an administrator")]
    NotAdmin,
}

impl Behind {
    pub(crate) fn of(job: Option<&JobRow>) -> Self {
        let Some(job) = job else {
            return Self::Nobody;
        };
        let marked = job.args.as_ref().and_then(|args| args.get(OPERATOR));
        match job.owner_id {
            Some(person) => Self::Person(person),
            None if marked == Some(&Value::Bool(true)) => Self::Operator,
            None => Self::Nobody,
        }
    }

    pub(crate) fn user(self) -> Option<UserId> {
        match self {
            Self::Person(person) => Some(person),
            Self::Operator | Self::Nobody => None,
        }
    }

    /// [`Self::judge`] for the account as it is stored now.
    pub(crate) async fn standing<DB>(
        self,
        pool: &Pool<DB>,
    ) -> Result<Result<Owners, Lapsed>, DbError>
    where
        DB: Backend,
        for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
        for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
        usize: ColumnIndex<DB::Row>,
        for<'x> bool: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
        for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
        for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
        for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
        for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
        for<'x> Vec<u8>: Decode<'x, DB> + Type<DB>,
        for<'x> Option<Vec<u8>>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
        for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
        for<'x> f64: Decode<'x, DB> + Type<DB>,
    {
        let account = match self {
            Self::Person(person) => UserRepo::<DB>::new(pool).get(person).await?,
            Self::Operator | Self::Nobody => None,
        };
        Ok(self.judge(account.map(|account| Standing {
            role: account.role,
            is_active: account.is_active,
        })))
    }

    /// The owners the job may name while its person's account is `account`, or why it must stop.
    pub(crate) fn judge(self, account: Option<Standing>) -> Result<Owners, Lapsed> {
        let person = match self {
            Self::Person(person) => person,
            Self::Operator => return Ok(Owners::Anyone),
            Self::Nobody => return Err(Lapsed::Gone),
        };
        let account = account.ok_or(Lapsed::Gone)?;
        if !account.is_active {
            return Err(Lapsed::Inactive);
        }
        let owners = Owners::of(Some(&account.role), Some(person));
        if Actor::new(person, account.role).is_admin() {
            Ok(owners)
        } else {
            Err(Lapsed::NotAdmin)
        }
    }
}
