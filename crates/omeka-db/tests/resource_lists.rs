//! The list reads the API serves straight from SQL: an item window with its total
//! (`ItemRepo::window`), every resource of one kind (`ResourceRepo::list_of_type`) and every site
//! page (`SiteRepo::list_all_pages`), on SQLite and, with the `mysql` feature, on MySQL and
//! MariaDB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::{ItemId, UserId};
use omeka_db::repos::{
    ItemFilter, ItemRepo, ItemSetRepo, ItemWindow, Joiner, ListOrder, MatchKind, MediaFilter,
    MediaRepo, MediaVisibility, QueryFilter, ResourceRepo, SiteRepo, UserRepo, ValueQuery,
};
use omeka_db::rows::{
    NewItem, NewItemSet, NewMedia, NewResource, NewSite, NewSitePage, NewUser, resource_type,
};

fn ids(page: &omeka_db::repos::ItemPage) -> Vec<ItemId> {
    page.rows.iter().map(|row| row.id()).collect()
}

on_both!(a_window_reads_one_page_and_the_filter_total, |pool| {
    let owner = UserRepo::<Db>::new(pool)
        .create(&NewUser {
            email: "owner@example.org".into(),
            name: "Owner".into(),
            password_hash: None,
            role: "author".into(),
            is_active: true,
            created: None,
        })
        .await
        .unwrap();
    let items = ItemRepo::<Db>::new(pool);
    let mut public = Vec::new();
    for _ in 0..3 {
        public.push(items.create(&NewItem::default()).await.unwrap().id());
    }
    let private_owned = items
        .create(&NewItem {
            resource: NewResource {
                owner_id: Some(owner.id),
                is_public: false,
                ..NewResource::default()
            },
            primary_media_id: None,
        })
        .await
        .unwrap()
        .id();
    let private_other = items
        .create(&NewItem {
            resource: NewResource {
                is_public: false,
                ..NewResource::default()
            },
            primary_media_id: None,
        })
        .await
        .unwrap()
        .id();

    let anyone = ItemWindow {
        visibility: MediaVisibility::Actor(None),
        ..ItemWindow::default()
    };
    let page = items.window(&anyone, 2, 0).await.unwrap();
    assert_eq!(page.total, 3, "an anonymous caller sees the public rows");
    assert_eq!(ids(&page), public[..2]);
    let tail = items.window(&anyone, 2, 2).await.unwrap();
    assert_eq!((tail.total, ids(&tail)), (3, vec![public[2]]));
    let past = items.window(&anyone, 2, 10).await.unwrap();
    assert_eq!(past.total, 3, "a window past the end still counts");
    assert!(past.rows.is_empty());
    let none = items.window(&anyone, 0, 0).await.unwrap();
    assert_eq!((none.total, none.rows.len()), (3, 0), "no row still counts");

    let signed_in = ItemWindow {
        visibility: MediaVisibility::Actor(Some(owner.id)),
        ..ItemWindow::default()
    };
    let page = items.window(&signed_in, 10, 0).await.unwrap();
    assert_eq!(page.total, 4, "public rows and the caller's own");
    assert!(ids(&page).contains(&private_owned));

    let newest = ItemWindow {
        descending: true,
        ..signed_in.clone()
    };
    let page = items.window(&newest, 2, 0).await.unwrap();
    assert_eq!(
        (page.total, ids(&page)),
        (4, vec![private_owned, public[2]])
    );
    let tail = items.window(&newest, 2, 2).await.unwrap();
    assert_eq!((tail.total, ids(&tail)), (4, vec![public[1], public[0]]));
    let past = items.window(&newest, 2, 10).await.unwrap();
    assert_eq!((past.total, past.rows.len()), (4, 0));

    let page = items.window(&ItemWindow::default(), 10, 0).await.unwrap();
    assert_eq!(page.total, 5, "view-all sees every row");
    assert_eq!(ids(&page).last(), Some(&private_other));

    let owned = ItemWindow {
        filter: ItemFilter {
            owner_id: Some(owner.id),
            is_public: Some(false),
            ..ItemFilter::default()
        },
        ..ItemWindow::default()
    };
    let page = items.window(&owned, 10, 0).await.unwrap();
    assert_eq!((page.total, ids(&page)), (1, vec![private_owned]));

    let nobody = ItemWindow {
        filter: ItemFilter {
            owner_id: Some(UserId(owner.id.0 + 100)),
            ..ItemFilter::default()
        },
        ..ItemWindow::default()
    };
    let page = items.window(&nobody, 10, 0).await.unwrap();
    assert_eq!((page.total, page.rows.len()), (0, 0));
});

on_both!(a_window_renders_the_id_list_and_the_item_sets, |pool| {
    let items = ItemRepo::<Db>::new(pool);
    let mut made = Vec::new();
    for _ in 0..4 {
        made.push(items.create(&NewItem::default()).await.unwrap().id());
    }
    let sets = ItemSetRepo::<Db>::new(pool);
    let set = sets.create(&NewItemSet::default()).await.unwrap();
    let other = sets.create(&NewItemSet::default()).await.unwrap();
    items.add_to_item_set(made[1], set.id()).await.unwrap();
    items.add_to_item_set(made[2], other.id()).await.unwrap();
    items.add_to_item_set(made[3], set.id()).await.unwrap();

    let listed = ItemWindow {
        ids: Some(vec![made[0].0 as i64, made[3].0 as i64]),
        ..ItemWindow::default()
    };
    let page = items.window(&listed, 10, 0).await.unwrap();
    assert_eq!((page.total, ids(&page)), (2, vec![made[0], made[3]]));

    let in_sets = ItemWindow {
        query: QueryFilter {
            item_set_ids: vec![set.id(), other.id()],
            ..QueryFilter::default()
        },
        ..ItemWindow::default()
    };
    let page = items.window(&in_sets, 10, 0).await.unwrap();
    assert_eq!(ids(&page), made[1..]);

    let both = ItemWindow {
        ids: Some(vec![made[1].0 as i64, made[2].0 as i64]),
        query: QueryFilter {
            item_set_ids: vec![set.id()],
            ..QueryFilter::default()
        },
        ..ItemWindow::default()
    };
    let page = items.window(&both, 10, 0).await.unwrap();
    assert_eq!((page.total, ids(&page)), (1, vec![made[1]]));

    let both_newest = ItemWindow {
        ids: Some(vec![made[1].0 as i64, made[3].0 as i64, made[2].0 as i64]),
        descending: true,
        ..both.clone()
    };
    let page = items.window(&both_newest, 1, 0).await.unwrap();
    assert_eq!((page.total, ids(&page)), (2, vec![made[3]]));

    let one_set = ItemWindow {
        filter: ItemFilter {
            item_set_id: Some(other.id()),
            ..ItemFilter::default()
        },
        ..ItemWindow::default()
    };
    let page = items.window(&one_set, 10, 0).await.unwrap();
    assert_eq!((page.total, ids(&page)), (1, vec![made[2]]));

    let none_listed = ItemWindow {
        ids: Some(Vec::new()),
        ..ItemWindow::default()
    };
    let page = items.window(&none_listed, 10, 0).await.unwrap();
    assert_eq!(page.total, 0, "an empty id list matches no item");
});

on_both!(an_item_window_orders_by_a_date_then_the_id, |pool| {
    let items = ItemRepo::<Db>::new(pool);
    let mut made = Vec::new();
    for (created, modified) in [
        ("2026-01-02 00:00:00", Some("2026-02-01 00:00:00")),
        ("2026-01-01 00:00:00", None),
        ("2026-01-02 00:00:00", Some("2026-02-01 00:00:00")),
        ("2026-01-01 00:00:00", None),
    ] {
        let id = items.create(&NewItem::default()).await.unwrap().id();
        sqlx::query("UPDATE resource SET created = ?, modified = ? WHERE id = ?")
            .bind(created)
            .bind(modified)
            .bind(id.0 as i64)
            .execute(pool)
            .await
            .unwrap();
        made.push(id);
    }
    let mut expected = [made[1], made[3], made[0], made[2]];
    for descending in [false, true] {
        for order in [ListOrder::Created, ListOrder::Modified] {
            let window = ItemWindow {
                order,
                descending,
                ..ItemWindow::default()
            };
            let page = items.window(&window, 3, 1).await.unwrap();
            assert_eq!((page.total, ids(&page)), (4, expected[1..].to_vec()));
        }
        expected.reverse();
    }

    // Property rows joined with `or` must not lift a private item, or one the window does not
    // name, into the answer.
    let without_value = |joiner| ValueQuery {
        property: None,
        kind: MatchKind::Exists,
        negated: true,
        text: String::new(),
        joiner,
    };
    sqlx::query("UPDATE resource SET is_public = ? WHERE id = ?")
        .bind(false)
        .bind(made[0].0 as i64)
        .execute(pool)
        .await
        .unwrap();
    let either = ItemWindow {
        ids: Some(vec![made[0].0 as i64, made[1].0 as i64]),
        query: QueryFilter {
            value: vec![without_value(Joiner::And), without_value(Joiner::Or)],
            ..QueryFilter::default()
        },
        visibility: MediaVisibility::Actor(None),
        ..ItemWindow::default()
    };
    let page = items.window(&either, 10, 0).await.unwrap();
    assert_eq!((page.total, ids(&page)), (1, vec![made[1]]));
});

on_both!(a_media_window_reads_one_page_and_the_filter_total, |pool| {
    let owner = UserRepo::<Db>::new(pool)
        .create(&NewUser {
            email: "owner@example.org".into(),
            name: "Owner".into(),
            password_hash: None,
            role: "author".into(),
            is_active: true,
            created: None,
        })
        .await
        .unwrap()
        .id;
    let items = ItemRepo::<Db>::new(pool);
    let media = MediaRepo::<Db>::new(pool);
    let mut made = Vec::new();
    // On a public item and on a private one: a public media, a private media of the owner and a
    // private media of nobody.
    for item_is_public in [true, false] {
        let item = items
            .create(&NewItem {
                resource: NewResource {
                    is_public: item_is_public,
                    ..NewResource::default()
                },
                primary_media_id: None,
            })
            .await
            .unwrap()
            .id();
        for (is_public, owner_id) in [(true, None), (false, Some(owner)), (false, None)] {
            let row = media
                .create(&NewMedia {
                    resource: NewResource {
                        is_public,
                        owner_id,
                        ..NewResource::default()
                    },
                    item_id: item,
                    media_type: Some("image/png".into()),
                    ..NewMedia::default()
                })
                .await
                .unwrap();
            made.push(row.id());
        }
    }
    let png = MediaFilter {
        media_type: Some("image/png".into()),
        ..MediaFilter::default()
    };
    let everyone = [0, 1, 2, 3, 4, 5].map(|index| made[index]).to_vec();
    // Nobody owns the private item, so only `view-all` sees its media, the owner's own included.
    let own = [0, 1].map(|index| made[index]).to_vec();
    let public = vec![made[0]];
    for (visibility, mut expected) in [
        (MediaVisibility::All, everyone),
        (MediaVisibility::Actor(Some(owner)), own),
        (MediaVisibility::Actor(None), public.clone()),
    ] {
        let query = QueryFilter {
            visibility,
            ..QueryFilter::default()
        };
        let total = expected.len() as i64;
        for descending in [false, true] {
            for (limit, offset) in [(2, 0), (2, 1), (10, 0), (0, 0), (2, 50)] {
                let page = media
                    .window(&png, &query, descending, limit, offset)
                    .await
                    .unwrap();
                let ids: Vec<_> = page.rows.iter().map(|row| row.id()).collect();
                let wanted: Vec<_> = expected
                    .iter()
                    .copied()
                    .skip(offset as usize)
                    .take(limit as usize)
                    .collect();
                assert_eq!((page.total, ids), (total, wanted), "{visibility:?}");
            }
            expected.reverse();
        }
    }

    // Property rows join with a bare OR, which must not lift a hidden media into the answer.
    let without_value = |joiner| ValueQuery {
        property: None,
        kind: MatchKind::Exists,
        negated: true,
        text: String::new(),
        joiner,
    };
    let either = QueryFilter {
        value: vec![without_value(Joiner::And), without_value(Joiner::Or)],
        visibility: MediaVisibility::Actor(None),
        ..QueryFilter::default()
    };
    let page = media.window(&png, &either, false, 10, 0).await.unwrap();
    let ids: Vec<_> = page.rows.iter().map(|row| row.id()).collect();
    assert_eq!((page.total, ids), (1, public.clone()));

    let named = |ids: Vec<i64>| QueryFilter {
        ids: Some(ids),
        ..QueryFilter::default()
    };
    let wanted = named(vec![public[0].0 as i64, -1]);
    let page = media.window(&png, &wanted, false, 10, 0).await.unwrap();
    let ids: Vec<_> = page.rows.iter().map(|row| row.id()).collect();
    assert_eq!((page.total, ids), (1, vec![public[0]]));
    let none = named(Vec::new());
    let page = media.window(&png, &none, false, 10, 0).await.unwrap();
    assert_eq!(page.total, 0, "an empty id list matches no media");
});

on_both!(a_kind_list_and_the_page_list_read_every_row, |pool| {
    let resources = ResourceRepo::<Db>::new(pool);
    let first = resources
        .create_annotation(&NewResource::default())
        .await
        .unwrap();
    ItemRepo::<Db>::new(pool)
        .create(&NewItem::default())
        .await
        .unwrap();
    let second = resources
        .create_annotation(&NewResource {
            is_public: false,
            ..NewResource::default()
        })
        .await
        .unwrap();
    let annotations: Vec<_> = resources
        .list_of_type(resource_type::VALUE_ANNOTATION)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(annotations, [first.resource.id, second.resource.id]);

    let sites = SiteRepo::<Db>::new(pool);
    let mut pages = Vec::new();
    for slug in ["a", "b"] {
        let site = sites
            .create(&NewSite {
                slug: slug.into(),
                theme: "default".into(),
                title: slug.into(),
                ..NewSite::default()
            })
            .await
            .unwrap();
        pages.push(
            sites
                .add_page(&NewSitePage {
                    site_id: site.id,
                    slug: "welcome".into(),
                    title: "Welcome".into(),
                    ..NewSitePage::default()
                })
                .await
                .unwrap()
                .id,
        );
    }
    let all: Vec<_> = sites
        .list_all_pages()
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(all, pages);
});

on_both!(
    the_visible_media_ids_are_the_ones_a_media_window_lists,
    |pool| {
        let owner = UserRepo::<Db>::new(pool)
            .create(&NewUser {
                email: "owner@example.org".into(),
                name: "Owner".into(),
                password_hash: None,
                role: "author".into(),
                is_active: true,
                created: None,
            })
            .await
            .unwrap()
            .id;
        let item = ItemRepo::<Db>::new(pool)
            .create(&NewItem::default())
            .await
            .unwrap()
            .id();
        let media = MediaRepo::<Db>::new(pool);
        let mut made = Vec::new();
        for (is_public, owner_id) in [(true, None), (false, Some(owner)), (false, None)] {
            let row = media
                .create(&NewMedia {
                    resource: NewResource {
                        is_public,
                        owner_id,
                        ..NewResource::default()
                    },
                    item_id: item,
                    ..NewMedia::default()
                })
                .await
                .unwrap();
            made.push(row.id());
        }
        for (visibility, count) in [
            (MediaVisibility::Actor(None), 1),
            (MediaVisibility::Actor(Some(owner)), 2),
            (MediaVisibility::All, 3),
        ] {
            let ids = media.visible_ids(visibility).await.unwrap();
            assert_eq!(ids, made[..count], "{visibility:?}");
            let query = QueryFilter {
                visibility,
                ..QueryFilter::default()
            };
            let filter = MediaFilter::default();
            let page = media.window(&filter, &query, false, 10, 0).await.unwrap();
            assert_eq!(page.total, count as i64, "{visibility:?}");
            let listed: Vec<_> = page.rows.iter().map(|row| row.id()).collect();
            assert_eq!(listed, ids, "{visibility:?}");
        }
    }
);
