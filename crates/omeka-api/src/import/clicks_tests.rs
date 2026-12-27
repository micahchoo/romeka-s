//! The click meter on the archives the proposer was built on: BHC006 and
//! S1 to S8. Each finds by itself the pinned edits that change the draft,
//! and every one of them is offered.

#![allow(clippy::expect_used)]

use std::cell::RefCell;
use std::collections::HashMap;

use serde_json::json;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::clicks::{Click, Metered, meter, meter_first_phase, offered};
use super::derive::tests::proposal_shapes::{judge, pinned};
use super::derive::tests::scenarios::S1_TO_S8;
use super::derive::tests::support;
use super::derive::{NoTags, Sheets, derive};
use super::placement::{Difference, ListFiles, Placement, differences};
use super::plan::{
    Auto, ColumnRef, CutEdit, Delimiter, Edit, EncodingChoice, FolderScope, ImportPlan, ListFile,
    Quote, ReadOptions, RecordKind, RelPath, SourceId,
};
use super::preview::proposal::fixes_tests as open;
use super::preview::proposal::{Evidence, FoundList, Proposal, RollUp, bhc006_tests, propose};
use super::sheet;

/// What a judge answers.
type Judged = (Proposal, Vec<Difference>);

/// The answers of `judge` to each of `asked`, from as many threads as the machine has.
fn side_by_side(asked: &[Vec<Edit>], judge: &(impl Fn(&[Edit]) -> Judged + Sync)) -> Vec<Judged> {
    let next = AtomicUsize::new(0);
    let answers: Vec<OnceLock<Judged>> = asked.iter().map(|_| OnceLock::new()).collect();
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    std::thread::scope(|scope| {
        for _ in 0..threads.min(asked.len()) {
            scope.spawn(|| {
                while let Some((edits, answer)) = {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    asked.get(at).zip(answers.get(at))
                } {
                    let _ = answer.set(judge(edits));
                }
            });
        }
    });
    answers
        .into_iter()
        .map(|answer| answer.into_inner().expect("each was judged"))
        .collect()
}

#[test]
fn bhc006_needs_two_offered_clicks() {
    // Judging this archive is nearly all the time of this crate's tests. The two meters ask about
    // the same edits, so one judge answers both and keeps its answers, and the edits a proposal
    // offers, which the meter tries one after the other, are judged side by side.
    let judge = bhc006_tests::judge();
    let known = RefCell::new(HashMap::<String, Judged>::new());
    let key = |edits: &[Edit]| serde_json::to_string(edits).expect("the edits as JSON");
    let remembering = |edits: &[Edit]| {
        if let Some(answer) = known.borrow().get(&key(edits)) {
            return Clone::clone(answer);
        }
        let mut asked = vec![edits.to_vec()];
        if let Some((_, before)) = edits.split_last()
            && let Some((proposal, _)) = known.borrow().get(&key(before))
        {
            asked.extend(offered(proposal).into_iter().map(|edit| {
                let mut tried = before.to_vec();
                tried.push(edit);
                tried
            }));
            asked.retain(|tried| !known.borrow().contains_key(&key(tried)));
        }
        let answers = side_by_side(&asked, &judge);
        known
            .borrow_mut()
            .extend(asked.iter().map(|tried| key(tried)).zip(answers));
        Clone::clone(&known.borrow()[&key(edits)])
    };
    let metered = meter(remembering);
    let extras = Edit::LeaveOut {
        scope: FolderScope {
            source: SourceId("s1".into()),
            folder: RelPath::parse("Extras").expect("a folder"),
        },
    };
    let narratives = Edit::Grain {
        list: ListFile {
            source: SourceId("s1".into()),
            file: RelPath::parse("BHC006_GMT_PN.xlsx").expect("a path"),
        },
        describes: RecordKind::Media,
    };
    assert_eq!(
        metered.clicks,
        [Click::Edit(extras), Click::Edit(narratives)],
        "the edits `import_shapes/proposal.rs` pins, found without reading them; {} differences as found",
        metered.as_found
    );
    assert_eq!(metered.gaps(), [].into(), "{:#?}", metered.left);
    phase_one_is_todays("bhc006", &remembering);

    // The memory would hide a judge that answers the same edits in two ways.
    let taken: Vec<Edit> = metered
        .clicks
        .iter()
        .filter_map(|click| match click {
            Click::Edit(edit) => Some(edit.clone()),
            _ => None,
        })
        .collect();
    for edits in [&[], &taken[..1], &taken[..]] {
        let (again, left) = judge(edits);
        let (first, found) = remembering(edits);
        assert_eq!(left, found, "the differences after {edits:?}");
        assert_eq!(
            serde_json::to_string(&again).expect("the proposal as JSON"),
            serde_json::to_string(&first).expect("the proposal as JSON"),
            "the proposal after {edits:?}"
        );
    }
}

#[test]
fn s1_to_s8_need_their_pinned_clicks() {
    for (shape, build) in S1_TO_S8 {
        let scenario = build();
        let (draft, _) = judge(&scenario, &[]);
        // A pinned edit that asks for what the draft chooses needs no click.
        let needed: Vec<Edit> = pinned(shape)
            .into_iter()
            .filter(|edit| {
                judge(&scenario, std::slice::from_ref(edit)).0.structure != draft.structure
            })
            .collect();
        let metered = meter(|edits| judge(&scenario, edits));
        let needed: Vec<Click> = needed.into_iter().map(Click::Edit).collect();
        assert_eq!(metered.clicks, needed, "{shape}");
        assert_eq!(metered.gaps(), [].into(), "{shape}: {:#?}", metered.left);
    }
}

/// Files of two items, AF_013 and AF_014, and one row per file. `Keywords`
/// share values in each item, `View` is each file's own, and `Digitized by`
/// is the same on every row of an item.
const FILES: [&str; 5] = [
    "BHC006_GMT_AF_013a.jpg",
    "BHC006_GMT_AF_013b.jpg",
    "BHC006_GMT_AF_013c.jpg",
    "BHC006_GMT_AF_014a.jpg",
    "BHC006_GMT_AF_014b.jpg",
];
const ROWS: &str = "File,Keywords,View,Digitized by\n\
BHC006_GMT_AF_013a.jpg,\"Natural History, Fossil, Front View\",Front,Shreyas Srivatsa\n\
BHC006_GMT_AF_013b.jpg,\"Natural History, Fossil, Top View\",Top,Shreyas Srivatsa\n\
BHC006_GMT_AF_013c.jpg,\"Natural History, Fossil\",Back,Shreyas Srivatsa\n\
BHC006_GMT_AF_014a.jpg,\"Brass, Lamp\",Front,Dilip Patil\n\
BHC006_GMT_AF_014b.jpg,\"Brass, Lamp\",Back,Dilip Patil\n";

fn rows() -> FoundList {
    let file = ListFile {
        source: SourceId("s1".into()),
        file: RelPath::parse("af.csv").expect("a path"),
    };
    let read = ReadOptions {
        encoding: EncodingChoice::Auto(Auto::Auto),
        delimiter: Delimiter::Auto,
        quote: Quote::Double,
        header_line: std::num::NonZeroU32::MIN,
        trim: true,
        sheet_name: None,
    };
    FoundList {
        sheet: sheet::read(ROWS.as_bytes(), &read, None),
        file,
    }
}

/// The proposal after `edits`, on a draft that holds no slot rule.
fn proposal(edits: &[Edit]) -> Proposal {
    let index = support::index(&FILES.map(|file| (file, support::JPEG)));
    let draft = support::plan(|_| {});
    let lists = vec![rows()];
    let evidence = Evidence {
        index: &index,
        lists: &lists,
        catalog: &support::catalog(),
        sources: &draft.sources,
        structure: &draft.structure,
        sheets: &Sheets::new(),
    };
    propose(&evidence, edits)
}

fn placed(plan: &ImportPlan) -> Placement {
    let sheets: Sheets = plan
        .structure
        .lists()
        .map(|(_, list)| (list.id.clone(), rows().sheet))
        .collect();
    let index = support::index(&FILES.map(|file| (file, support::JPEG)));
    let model = derive(&index, &sheets, plan, &support::catalog(), &NoTags);
    Placement::of_model(&model, plan, &ListFiles::new(plan, &sheets))
}

fn column(index: u32, header: &str) -> ColumnRef {
    ColumnRef {
        index,
        header: header.into(),
    }
}

#[test]
fn a_column_on_the_other_level_is_one_offered_click() {
    // The wanted plan is the proposal with three fields: the keywords on the
    // item, the view and the digitizer on each file.
    let mut wanted = serde_json::to_value(support::plan(|_| {})).expect("the plan as JSON");
    wanted["structure"] =
        serde_json::to_value(&proposal(&[]).structure).expect("the structure as JSON");
    let series = &mut wanted["structure"]["levels"][0];
    assert_eq!(series["kind"], "series");
    let read = |index: u32, header: &str| {
        json!({ "sources": [{ "from": "column", "sheet": "af.csv",
                              "column": { "index": index, "header": header } }],
                "combine": "all" })
    };
    let mapped = |index: u32, header: &str, split: Option<&str>| {
        json!({ "column": { "index": index, "header": header },
                "options": { "split": split, "type": "literal", "lang": null, "private": false } })
    };
    series["lists"][0]["columns"] = json!([
        mapped(1, "Keywords", Some(",")),
        mapped(2, "View", None),
        mapped(3, "Digitized by", None),
    ]);
    series["slots"]["item"]["dcterms:subject"] = read(1, "Keywords");
    series["slots"]["media"]["dcterms:description"] = read(2, "View");
    series["slots"]["media"]["dcterms:contributor"] = read(3, "Digitized by");
    let wanted = ImportPlan::from_json(&wanted.to_string()).expect("the wanted plan");
    let want = placed(&wanted);

    let metered = meter(|edits| {
        let proposal = proposal(edits);
        let plan = ImportPlan {
            structure: proposal.structure.clone(),
            edits: edits.to_vec(),
            ..wanted.clone()
        };
        let got = placed(&plan).with_picks(&proposal);
        let found = differences(&want, &got);
        (proposal, found)
    });
    let file = rows().file;
    assert_eq!(
        metered.as_found, 1,
        "the keywords and the view sit where the proposal puts them"
    );
    assert_eq!(
        metered.clicks,
        [Click::Column {
            list: file,
            column: column(3, "Digitized by"),
            to: RollUp::File,
        }],
        "the digitizer is the same on each row of an item, so the proposal \
         puts it on the item; its rival segment is the click"
    );
    assert_eq!(metered.gaps(), [].into(), "{:#?}", metered.left);
}

#[test]
fn a_column_one_side_does_not_place_is_no_difference() {
    let found = proposal(&[]);
    let plan = ImportPlan {
        structure: found.structure.clone(),
        ..support::plan(|_| {})
    };
    let bare = placed(&plan);
    let picked = bare.clone().with_picks(&found);
    assert!(bare.columns.is_empty(), "the draft maps no column");
    assert_eq!(
        picked.columns.get(&(rows().file, column(2, "View"))),
        Some(&RollUp::File)
    );
    let unplaced: Vec<Difference> = differences(&picked, &bare);
    assert_eq!(unplaced, [], "a column only one side places is hand work");
}

/// The kinds of the corrections the meter took, and the instances each
/// holds, in the meter's order.
fn taken(metered: &Metered) -> Vec<(&'static str, usize)> {
    metered
        .corrections
        .iter()
        .map(|click| match click {
            Click::Edit(Edit::OneItem { joins, .. }) => ("oneItem", joins.len()),
            Click::Edit(Edit::RowIs { pairs, .. }) => ("rowIs", pairs.len()),
            Click::Edit(Edit::DescribesNothing { rows, .. }) => ("describesNothing", rows.len()),
            Click::Untick { .. } => ("untick", 1),
            other => panic!("not a correction: {other:?}"),
        })
        .collect()
}

/// An open scenario through the meter: its differences as found, then the
/// corrections it takes after today's clicks and the gaps they leave.
fn metered(case: &str, scenario: &open::Scenario, as_found: &[(&'static str, usize)]) -> Metered {
    assert_eq!(
        scenario.as_found(),
        as_found.iter().copied().collect(),
        "{case}"
    );
    meter(scenario.judge())
}

#[test]
fn an_open_scenario_takes_its_clicks_and_corrections() {
    let cases = [
        (
            "parts named by the whole are one item",
            open::parts_named_by_the_whole(),
            &[("filesSplit", 2)][..],
            vec![],
            &[("oneItem", 3)][..],
            &[][..],
        ),
        // Today's loop first takes the cut at three places: it joins 2019.4.2
        // and 2019.4.5 with their parts, and leaves the two names of two places
        // out. That leaves fewer differences than the join offer alone would,
        // and no correction makes a left-out file an item again.
        (
            "a range part joins its object",
            open::a_range_part(),
            &[("filesSplit", 3)],
            vec![Click::Edit(Edit::Items {
                scope: open::scope(""),
                cut: CutEdit::Places { places: 3 },
            })],
            &[],
            &[("leftOut", 2)],
        ),
        (
            "a row one typo from a file pairs it",
            open::a_row_one_typo_from_a_file(),
            &[("row", 1), ("rowItem", 1)],
            vec![],
            &[("rowIs", 1)],
            &[],
        ),
        (
            "rows for things never digitized leave",
            open::rows_for_things_never_digitized(),
            &[("row", 2), ("rowItem", 2)],
            vec![],
            &[("describesNothing", 2)],
            &[],
        ),
        (
            "a row naming a part pairs that file",
            open::a_row_naming_a_part(),
            &[("row", 2)],
            vec![],
            &[("rowIs", 2)],
            &[],
        ),
        // The join keeps the key of the item it joins, so the register row
        // does not pair by its join: it then points at the joined item, one
        // character from its file. The join alone changes the count of
        // differences by nothing, so the meter takes the two together.
        (
            "one row for two parts joins them",
            open::one_row_for_two_parts(),
            &[("filesSplit", 1), ("rowItem", 1)],
            vec![],
            &[("oneItem", 1), ("rowIs", 1)],
            &[],
        ),
        (
            "a typo and a split need two corrections",
            open::a_typo_and_a_split(),
            &[("filesSplit", 2), ("row", 1), ("rowItem", 1)],
            vec![],
            &[("oneItem", 3), ("rowIs", 1)],
            &[],
        ),
    ];
    for (case, scenario, as_found, clicks, corrections, gaps) in cases {
        let metered = metered(case, &scenario, as_found);
        assert_eq!(metered.clicks, clicks, "{case}");
        assert_eq!(taken(&metered), corrections, "{case}");
        assert_eq!(
            metered.gaps(),
            gaps.iter().copied().collect(),
            "{case}: {:#?}",
            metered.left
        );
    }
}

#[test]
fn an_ambiguous_row_is_not_offered() {
    let metered = metered(
        "an ambiguous row",
        &open::an_ambiguous_row(),
        &[("row", 1), ("rowItem", 1)],
    );
    assert_eq!(metered.clicks, []);
    assert_eq!(taken(&metered), [], "a guess between two files is no click");
    assert_eq!(
        metered.gaps(),
        [("row", 1), ("rowItem", 1)].into(),
        "the row stays a gap: only the person knows its file"
    );
}

/// A meter's judge, as the tests hand it over.
type Judge<'j> = &'j dyn Fn(&[Edit]) -> (Proposal, Vec<Difference>);

fn phase_one_is_todays(name: &str, judge: Judge<'_>) {
    let first = meter_first_phase(judge);
    let both = meter(judge);
    assert!(first.corrections.is_empty(), "{name}");
    assert_eq!(
        both.clicks, first.clicks,
        "{name}: phase 1 takes today's clicks"
    );
    assert_eq!(both.as_found, first.as_found, "{name}");
    assert!(
        both.left.len() <= first.left.len(),
        "{name}: the second phase leaves at most what the first left"
    );
    if both.corrections.is_empty() {
        assert_eq!(
            both.left, first.left,
            "{name}: no correction, the same gaps"
        );
    }
}

#[test]
fn phase_one_is_todays_meter() {
    for (shape, build) in S1_TO_S8 {
        let scenario = build();
        phase_one_is_todays(shape, &|edits| judge(&scenario, edits));
    }
    for (name, build) in [
        (
            "parts",
            open::parts_named_by_the_whole as fn() -> open::Scenario,
        ),
        ("range", open::a_range_part),
        ("typo", open::a_row_one_typo_from_a_file),
        ("ambiguous", open::an_ambiguous_row),
        ("never", open::rows_for_things_never_digitized),
        ("part", open::a_row_naming_a_part),
        ("two rows", open::one_row_for_two_parts),
        ("both", open::a_typo_and_a_split),
    ] {
        let scenario = build();
        let judge = scenario.judge();
        phase_one_is_todays(name, &judge);
    }
}

#[test]
fn the_held_out_line_counts_corrections_among_the_clicks() {
    let metered = metered(
        "a typo and a split",
        &open::a_typo_and_a_split(),
        &[("filesSplit", 2), ("row", 1), ("rowItem", 1)],
    );
    assert_eq!(
        metered.line(),
        "2 offered clicks (2 of them corrections), 0 gaps"
    );
    let ambiguous = meter(open::an_ambiguous_row().judge());
    assert_eq!(
        ambiguous.line(),
        "0 offered clicks (0 of them corrections), 2 gaps: row 1, rowItem 1"
    );
}
