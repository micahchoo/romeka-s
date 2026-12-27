//! The fields an archive makes for itself, in its own vocabulary, prefix `local`.
//!
//! A person names a field with a label in any script. The label finds the field again; the local
//! name is only its address. The name stays ASCII, because Omeka S reads a term with
//! `Vocabulary::TERM_REGEX` (`/^[a-z0-9_-]+:[a-z0-9_-]+$/i`): it finds no value, no sort and no
//! filter under another name. The import (`import/run/prelude.rs`) and `POST /api/romeka/fields`
//! both name fields here.

use omeka_db::repos::{Paging, PropertyFilter, PropertyRepo, VocabularyRepo};
use omeka_db::rows::PropertyRow;
use omeka_db::with_db;
use serde_json::json;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::errors::ApiError;
use crate::messages;
use crate::read::{Api, ApiResponse, db_error};
use crate::write::body::Payload;

/// The prefix of the vocabulary that holds the fields.
pub const PREFIX: &str = "local";

/// `property.local_name` holds 190 characters. This leaves room for the number.
const MAX_BASE: usize = 150;

/// How often a create that lost its name to another request looks again.
const ATTEMPTS: usize = 5;

/// The words of a label in lower case. Accents, vowel signs and the virama belong to their word;
/// the joiners, which only choose a letter's shape, are left out.
fn words(label: &str) -> String {
    label
        .nfc()
        .filter(|c| !matches!(c, '\u{200c}' | '\u{200d}'))
        .collect::<String>()
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && !is_combining_mark(c))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether two labels name one field: "Shelf mark" and "shelf-mark" do.
#[must_use]
pub fn same_label(a: &str, b: &str) -> bool {
    let (a_words, b_words) = (words(a), words(b));
    if a_words.is_empty() && b_words.is_empty() {
        a.trim() == b.trim()
    } else {
        a_words == b_words
    }
}

/// The field of the local vocabulary with this label, the oldest when several have it. `fields`
/// are the vocabulary's properties in id order.
#[must_use]
pub fn labelled<'a>(label: &str, fields: &'a [PropertyRow]) -> Option<&'a PropertyRow> {
    fields.iter().find(|field| same_label(&field.label, label))
}

/// A free local name for a new field: the ASCII letters and digits of the label in camel case,
/// as the standard vocabularies write theirs ("Number of pages" is `numberOfPages`), or `field`
/// when it has none, with a number when another field has that name.
#[must_use]
pub fn free_name(label: &str, fields: &[PropertyRow]) -> String {
    let plain: String = label.nfd().filter(|c| !is_combining_mark(*c)).collect();
    let mut base = String::new();
    for word in plain
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let word = word.to_ascii_lowercase();
        let (first, rest) = word.split_at(1);
        if base.is_empty() {
            base.push_str(first);
        } else {
            base.push_str(&first.to_ascii_uppercase());
        }
        base.push_str(rest);
    }
    if !base.starts_with(|c: char| c.is_ascii_alphabetic()) {
        base.insert_str(0, "field");
    }
    base.truncate(MAX_BASE);
    let taken = |name: &str| {
        fields
            .iter()
            .any(|field| field.local_name.eq_ignore_ascii_case(name))
    };
    if !taken(&base) {
        return base;
    }
    let mut number = 2_usize;
    while taken(&format!("{base}{number}")) {
        number += 1;
    }
    format!("{base}{number}")
}

/// `POST /api/romeka/fields` with `{"o:label"}`: the archive's own field with this label, made
/// with its vocabulary when there is none. Both creates are the ordinary API creates, with their
/// access rules.
///
/// # Errors
/// 422 without a label, and whatever the two creates refuse.
pub async fn field(mut api: Api<'_>, bytes: &[u8]) -> Result<ApiResponse, ApiError> {
    let payload = Payload::parse(bytes)?;
    let label = payload.str_member("o:label").unwrap_or("").trim();
    if label.is_empty() {
        return Err(ApiError::Validation(
            [(
                "o:label".to_string(),
                vec![messages::LABEL_EMPTY.to_string()],
            )]
            .into(),
        ));
    }
    let mut refused = None;
    for _ in 0..ATTEMPTS {
        let vocabulary = with_db!(api.pool(), |db| VocabularyRepo::new(db)
            .get_by_prefix(PREFIX)
            .await)
        .map_err(db_error)?;
        let Some(vocabulary) = vocabulary else {
            let made = create(
                &api,
                "vocabularies",
                &json!({
                    "o:namespace_uri": format!("{}/vocab/{PREFIX}/", api.base().as_str()),
                    "o:prefix": PREFIX,
                    "o:label": "Local fields",
                    "o:comment": "Fields this archive made for itself.",
                }),
            )
            .await;
            match made {
                Err(error @ ApiError::Validation(_)) => refused = Some(error),
                Err(error) => return Err(error),
                Ok(_) => {}
            }
            continue;
        };
        if api.catalog().prefix(vocabulary.id).is_empty() {
            api.reload_catalog().await?;
        }
        let fields = with_db!(api.pool(), |db| PropertyRepo::new(db)
            .list(
                &PropertyFilter {
                    vocabulary_id: Some(vocabulary.id),
                    ..PropertyFilter::default()
                },
                &Paging::default()
            )
            .await)
        .map_err(db_error)?;
        if let Some(found) = labelled(label, &fields) {
            return api.read_member("properties", &found.id.0.to_string()).await;
        }
        let made = create(
            &api,
            "properties",
            &json!({
                "o:vocabulary": { "o:id": vocabulary.id.0 },
                "o:local_name": free_name(label, &fields),
                "o:label": label,
            }),
        )
        .await;
        match made {
            // Another request took the name between the list and the insert.
            Err(error @ ApiError::Validation(_)) => refused = Some(error),
            answer => return answer,
        }
    }
    Err(refused.unwrap_or_else(|| ApiError::internal("the local vocabulary was not made")))
}

async fn create(
    api: &Api<'_>,
    resource: &str,
    body: &serde_json::Value,
) -> Result<ApiResponse, ApiError> {
    api.create(
        resource,
        body.to_string().as_bytes(),
        Some("application/json"),
    )
    .await
}

#[cfg(test)]
mod tests {
    use omeka_db::ids::{PropertyId, VocabularyId};

    use super::*;

    fn fields(named: &[(&str, &str)]) -> Vec<PropertyRow> {
        named
            .iter()
            .zip(1..)
            .map(|((name, label), id)| PropertyRow {
                id: PropertyId(id),
                owner_id: None,
                vocabulary_id: VocabularyId(1),
                local_name: (*name).to_string(),
                label: (*label).to_string(),
                comment: None,
            })
            .collect()
    }

    #[test]
    fn a_name_is_the_labels_ascii_words_in_camel_case() {
        for (label, name) in [
            ("Number of pages", "numberOfPages"),
            ("  OLD accession-no. ", "oldAccessionNo"),
            ("Estado de conservación", "estadoDeConservacion"),
            ("1st owner", "field1stOwner"),
            ("स्थान (Place)", "place"),
            ("लेखक", "field"),
            ("???", "field"),
        ] {
            assert_eq!(free_name(label, &[]), name, "{label}");
        }
        assert_eq!(free_name(&"a".repeat(300), &[]).len(), MAX_BASE);
    }

    #[test]
    fn a_taken_name_gets_the_first_free_number() {
        let made = fields(&[("field", "लेखक"), ("field2", "ಸ್ಥಳ"), ("edition", "Edition")]);
        assert_eq!(free_name("स्थान", &made), "field3");
        assert_eq!(free_name("Édition", &made), "edition2");
        assert_eq!(free_name("Field 2", &made), "field22");
    }

    #[test]
    fn a_label_finds_its_field_however_it_was_typed() {
        // The stored name need not follow from the label.
        let made = fields(&[
            ("सथान", "स्थान"),
            ("shelfMark", "Shelf mark"),
            ("field", "सड\u{93c}क"),
        ]);
        let name = |label| labelled(label, &made).map(|row| row.local_name.as_str());
        assert_eq!(name("स्थान"), Some("सथान"));
        assert_eq!(name("स्\u{200d}थान"), Some("सथान"));
        assert_eq!(name(" shelf-MARK "), Some("shelfMark"));
        assert_eq!(name("स\u{95c}क"), Some("field"), "one letter, or two");
    }

    #[test]
    fn labels_that_differ_by_a_sign_are_two_fields() {
        for (a, b) in [
            ("क्रम", "कर्म"),
            ("पता", "पत्ता"),
            ("Edition", "Édition"),
            ("#", "?"),
        ] {
            assert!(!same_label(a, b), "{a} {b}");
        }
    }
}
