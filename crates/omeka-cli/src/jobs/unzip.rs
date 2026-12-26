//! `Romeka\Job\ImportUnzip`: a finished `.zip` upload unpacked into its
//! import's staging area (`omeka_api::import::unzip`). Its args are
//! `{"importId": n, "upload": id}`.
//!
//! The log gets one line per entry left out or renamed, then the outcome. A
//! refused ZIP ends the job `error` with the refusal as the last log line,
//! which the admin shows.

use async_trait::async_trait;
use omeka_api::import::staging::Limits;
use omeka_api::import::unzip::{Note, UNZIP_JOB, UnzipError, unzip_upload};
use omeka_api::messages;
use omeka_db::ids::ImportId;
use omeka_db::with_db;

use super::{Job, JobContext, JobError};

/// `Romeka\Job\ImportUnzip`.
pub struct ImportUnzip;

#[async_trait]
impl Job for ImportUnzip {
    fn class(&self) -> &'static str {
        UNZIP_JOB
    }

    async fn perform(&self, context: &JobContext<'_>) -> Result<(), JobError> {
        let import = context
            .arg("importId")
            .and_then(serde_json::Value::as_u64)
            .map(ImportId)
            .ok_or_else(|| {
                JobError::InvalidArgument("missing number argument \"importId\"".into())
            })?;
        let upload = context
            .arg("upload")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| JobError::InvalidArgument("missing string argument \"upload\"".into()))?
            .to_string();
        let settings = omeka_api::settings::upload_settings(context.pool).await?;
        match with_db!(context.pool, |db| unzip_upload(
            db,
            &context.env.store,
            import,
            &upload,
            Limits::from(settings),
        )
        .await)
        {
            Ok(unpacked) => {
                // In one write: each write stores the whole log again, so one per note costs the
                // square of the notes.
                let mut lines: Vec<String> = unpacked.notes.iter().map(Note::message).collect();
                lines.push(messages::import_zip_unpacked(unpacked.files));
                context.log(&lines.join("\n")).await
            }
            Err(UnzipError::Refused(refusal)) => Err(JobError::Runtime(refusal.message())),
            Err(error) => Err(JobError::Runtime(error.to_string())),
        }
    }
}
