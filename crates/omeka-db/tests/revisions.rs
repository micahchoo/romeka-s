//! The count of a record's saves, and the save that names a state which is not there any more.
//! Each body runs on SQLite, and on MySQL or MariaDB as `tests/mysql.rs` does.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::UserId;
use omeka_db::repos::{ItemSetRepo, RevisionRepo, TemplateRepo, UserRepo};
use omeka_db::rows::{
    AsRead, Counted, ItemSetRow, NewItemSet, NewTemplate, NewUser, Revision, Saver,
};

fn replaces(number: u64, set: &ItemSetRow, user: Option<UserId>) -> Saver {
    Saver {
        user,
        replaces: Some(Revision {
            number,
            modified: set.resource.modified,
        }),
    }
}

macro_rules! set {
    ($pool:expr) => {
        ItemSetRepo::<Db>::new($pool)
            .create(&NewItemSet::default())
            .await
            .unwrap()
    };
}

/// Save the set as it is stored now.
macro_rules! save {
    ($pool:expr, $set:expr, $saver:expr) => {{
        let repo = ItemSetRepo::<Db>::new($pool);
        let row = repo.get($set.id()).await.unwrap().unwrap();
        let read = AsRead {
            row: row.clone(),
            values: None,
        };
        repo.save(&read, &row, None, $saver).await
    }};
}

macro_rules! last {
    ($pool:expr, $record:expr) => {
        RevisionRepo::<Db>::new($pool).last($record).await.unwrap()
    };
}

on_both!(each_save_counts_one_and_an_old_number_is_refused, |pool| {
    let set = set!(pool);
    let record = Counted::Resource(set.resource.id);
    assert_eq!(last!(pool, record), None);
    let ada = UserRepo::<Db>::new(pool)
        .create(&NewUser {
            email: "ada@example.com".to_string(),
            name: "Ada".to_string(),
            password_hash: None,
            role: "editor".to_string(),
            is_active: true,
            created: None,
        })
        .await
        .unwrap()
        .id;

    // All in one second: only the number tells these states apart.
    save!(pool, set, replaces(0, &set, Some(ada))).unwrap();
    let set = ItemSetRepo::<Db>::new(pool)
        .get(set.id())
        .await
        .unwrap()
        .unwrap();
    assert!(
        save!(pool, set, replaces(0, &set, None))
            .unwrap_err()
            .is_stale()
    );
    let one = last!(pool, record).unwrap();
    assert_eq!((one.number, one.user), (1, Some(ada)));

    // A save that names nothing is not refused, and counts.
    save!(pool, set, Saver::default()).unwrap();
    assert!(
        save!(pool, set, replaces(1, &set, None))
            .unwrap_err()
            .is_stale()
    );
    let two = last!(pool, record).unwrap();
    assert_eq!((two.number, two.user), (2, None));
});

on_both!(a_write_that_does_not_count_is_seen_by_its_date, |pool| {
    let set = set!(pool);
    sqlx::query("UPDATE resource SET modified = '2001-01-01 00:00:00' WHERE id = ?")
        .bind(set.resource.id.0 as i64)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        save!(pool, set, replaces(0, &set, None))
            .unwrap_err()
            .is_stale()
    );
    assert_eq!(last!(pool, Counted::Resource(set.resource.id)), None);
});

on_both!(the_count_goes_on_when_its_person_is_deleted, |pool| {
    let users = UserRepo::<Db>::new(pool);
    let ada = users
        .create(&NewUser {
            email: "ada@example.com".to_string(),
            name: "Ada".to_string(),
            password_hash: None,
            role: "editor".to_string(),
            is_active: true,
            created: None,
        })
        .await
        .unwrap()
        .id;
    let set = set!(pool);
    save!(pool, set, replaces(0, &set, Some(ada))).unwrap();
    users.delete(ada).await.unwrap();
    let kept = last!(pool, Counted::Resource(set.resource.id)).unwrap();
    assert_eq!((kept.number, kept.user), (1, None));
});

// First saves of neighbours have no row to lock. Each must wait for nobody.
on_both!(first_saves_of_many_records_at_once_all_count, |pool| {
    let mut sets = Vec::new();
    for _ in 0..24 {
        sets.push(set!(pool));
    }
    let saves = sets.iter().map(|set| {
        let (pool, set) = (pool.clone(), set.clone());
        tokio::spawn(async move { save!(&pool, set, replaces(0, &set, None)) })
    });
    for save in saves.collect::<Vec<_>>() {
        assert!(save.await.unwrap().unwrap());
    }
    for set in &sets {
        let count = last!(pool, Counted::Resource(set.resource.id));
        assert_eq!(count.unwrap().number, 1);
    }
});

on_both!(of_two_saves_from_one_state_at_once_one_is_refused, |pool| {
    for _ in 0..10 {
        let set = set!(pool);
        let saves = [(); 2].map(|()| {
            let (pool, set) = (pool.clone(), set.clone());
            tokio::spawn(async move { save!(&pool, set, replaces(0, &set, None)) })
        });
        let mut refused = 0;
        for save in saves {
            match save.await.unwrap() {
                Err(error) => {
                    // The second read the first's row, or found it changed under the lock.
                    assert!(error.is_stale() || error.is_conflict(), "{error}");
                    refused += 1;
                }
                Ok(found) => assert!(found),
            }
        }
        assert_eq!(refused, 1);
    }
});

on_both!(records_of_two_kinds_with_one_id_count_apart, |pool| {
    let set = set!(pool);
    save!(pool, set, replaces(0, &set, None)).unwrap();
    let new = NewTemplate {
        owner_id: None,
        resource_class_id: None,
        title_property_id: None,
        description_property_id: None,
        label: "Letter".to_string(),
    };
    let template = TemplateRepo::<Db>::new(pool).create(&new).await.unwrap();
    assert_eq!(template.id.0, set.resource.id.0, "the ids meet");
    assert_eq!(last!(pool, Counted::Template(template.id)), None);
});
