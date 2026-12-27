//! `web/admin/src/generated/access.json`: what each role may write, as the
//! checks of this crate answer it. The admin hides a control by this file, so
//! it keeps no list of roles that can differ from the server's.
//!
//! For each resource and operation, `any` names the roles that may write any
//! row and `own` the roles that may write only a row they own. A site's update
//! and delete also follow its site permissions, which the admin reads from the
//! site, and no one deletes their own account; neither is a rule per role.

use std::collections::BTreeMap;

use omeka_core::ids::UserId as CoreUserId;
use omeka_core::permissions::{Action, Context, Role};
use omeka_db::ids::UserId;
use serde::Serialize;

use super::access;
use crate::auth::Actor;
use crate::routes::Operation;

const ROLES: [&str; 6] = [
    "global_admin",
    "site_admin",
    "editor",
    "reviewer",
    "author",
    "researcher",
];

const RESOURCES: [&str; 11] = [
    "assets",
    "custom_vocabs",
    "item_sets",
    "items",
    "media",
    "properties",
    "resource_classes",
    "resource_templates",
    "sites",
    "users",
    "vocabularies",
];

const ME: UserId = UserId(1);
const OTHER: UserId = UserId(2);

#[derive(Serialize)]
struct Roles {
    any: Vec<&'static str>,
    own: Vec<&'static str>,
}

/// Whether both levels of the write check accept `role` on a row of `owner`.
fn accepts(role: &'static str, resource: &str, operation: Operation, owner: UserId) -> bool {
    let actor = Actor::new(ME, role);
    if access::adapter(&actor, resource, operation).is_err() {
        return false;
    }
    let account = Context::User {
        id: CoreUserId::new(owner.0),
        role: Role::Researcher,
    };
    let (owner, class) = (Some(owner), "");
    match (resource, operation) {
        ("sites", Operation::Create) => access::creates_site(actor.role()),
        (_, Operation::Create) | ("properties" | "resource_classes", _) => true,
        ("sites", _) => access::owned_entity(&actor, class, owner).is_ok(),
        ("custom_vocabs", _) => super::term_lists::entity(&actor, owner, operation).is_ok(),
        ("vocabularies", _) => access::vocabulary_entity(&actor, class, owner).is_ok(),
        ("users", Operation::Update) => actor.is_allowed(Action::Update, &account),
        ("users", _) => access::user_entity(&actor, class, OTHER, "researcher").is_ok(),
        (_, Operation::Delete) => access::resource_entity(&actor, class, owner).is_ok(),
        _ => access::resource_entity_update(&actor, class, owner).is_ok(),
    }
}

fn roles(resource: &str, operation: Operation) -> Roles {
    let any = |role: &&'static str| accepts(role, resource, operation, OTHER);
    Roles {
        any: ROLES.into_iter().filter(any).collect(),
        own: ROLES
            .into_iter()
            .filter(|role| !any(role) && accepts(role, resource, operation, ME))
            .collect(),
    }
}

/// The admin's file is what the checks answer, byte for byte. A difference
/// fails with the command that rewrites it.
#[test]
fn the_generated_access_file_is_what_the_checks_answer() {
    const FILE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../web/admin/src/generated/access.json"
    );
    let table: BTreeMap<&str, BTreeMap<&str, Roles>> = RESOURCES
        .into_iter()
        .map(|resource| {
            let acts = [
                ("create", Operation::Create),
                ("update", Operation::Update),
                ("delete", Operation::Delete),
            ];
            let row = acts.map(|(act, operation)| (act, roles(resource, operation)));
            (resource, BTreeMap::from(row))
        })
        .collect();
    let rendered = format!("{}\n", serde_json::to_string_pretty(&table).unwrap());
    if std::env::var_os("UPDATE_GENERATED").is_some() {
        std::fs::write(FILE, &rendered).unwrap();
        return;
    }
    assert_eq!(
        std::fs::read_to_string(FILE).unwrap_or_default(),
        rendered,
        "run UPDATE_GENERATED=1 cargo test -p omeka-api access_file to rewrite {FILE}"
    );
}
