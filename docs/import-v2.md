# Import v2: contract

This file is the contract every import v2 unit builds against. A unit that needs a change reports it
to the coordinator; it does not drift. The v1 contract and run log stay in `docs/archive-import.md`.
The v1 findings, with stable ids A01–A88, are in `docs/import-v1-assumptions.md`.

Why v2 exists: an affordance read of v1 (2026-10-20) found 88 assumptions about the archive's shape,
41 of them silent. v1 read one fixed signal for each structural decision (item from the file name,
set from the folder, type from the set, join on the exact identifier) and let a person correct
values but never structure. v2 keeps the rule as the primary, reviewable artifact and adds
decisions: corrections that survive the next derive. The goal is upstream CSV Import parity
(CSVImport 2.6.2) plus the extras under "Beyond upstream".

## Definition of done

1. Every unit in the Units table is merged into main with a verdict in the run log:
   `unit-test-verified` or better, `live-ui-verified` for admin units.
   *Status 2026-10-22: not met.* Every unit is on main. `import2/base` merged into main at
   `10fe7da` on 2026-10-20, with the MySQL runtime (`a717775`) and the close of A01 to A88
   (`3852548`) in it. P10b and I-close have no row in the run log. The run log holds
   `unit-test-verified` rows up to P5-actions. The later rows say `verified` without a test
   count, because the commit messages carry none.
2. The scenario suite passes as e2e specs on SQLite; the server-side scenarios also pass on MySQL 8
   and MariaDB 11.
   *Status 2026-10-20: not met.* S1, S2 to S8, S15 and S16 pass at model level
   (`crates/omeka-api/src/import/derive/tests/scenarios.rs`), and S1, S4, S6, S8, S9, S10, S13
   and S17 run through the CLI and the routes
   (`crates/omeka-cli/tests/import_run.rs`, `import_actions.rs`, `import_undo.rs`). The browser spec
   `web/admin/e2e/specs/archive-import.spec.ts` drives five flows (Simple pass with an undo that
   keeps an edited item, Simple and Advanced agreeing, the pairs list, a ZIP upload, a delete
   that needs its count). The ZIP flow uses a plain ZIP; the cp437 name, the escaping entry and the bomb of S11 are unit and CLI tests (`unzip/tests.rs`, `import_staging.rs`). S12, S14, S18, S19 and S20 have unit or route tests and no e2e spec.
   The import tables are tested on MySQL 8 and MariaDB 11 (`crates/omeka-db/tests/import_db/`).
   `romeka serve` and the CLI open a MySQL or MariaDB server with `--database-url`, and the server
   tests that build on `crates/omeka-server/tests/imports_fixture/` run on MySQL when
   `ROMEKA_MYSQL_URL` names a server (`tests/common/engine.rs`). No MySQL run of the scenarios is recorded here.
3. Every row A01–A88 has its "Closed by" cell filled: a test name, or a `docs/compat.md` row that
   records an accepted limit and its reason.
   *Status 2026-12-25: met.* 85 rows name a test, and three (A73, A76, A81) name a compat row.
4. Gates pass: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test --workspace`, admin `typecheck`, `lint`, `test`, `build`, `e2e`, `perf:check`. New
   admin strings exist in every locale, and changed English strings are translated again.
   *Status 2026-10-20: not shown.* Each unit ran its own gates. No workspace-wide run is recorded
   on the merged branch. The seven Indic locales hold the import screens (commit `f91816b`) and
   the server messages (commit `ce7a175`).

## Words

Each term has one meaning, in code and in prose.

- **Import**: one stored record (`romeka_import`). A *draft* until it runs, then a *ledger entry*.
- **Source**: where evidence comes from: a **folder** under a named archive root, or the import's
  **staging** area (uploads). A source has a stable `id` in the plan.
- **Evidence index**: the list of entries the import last scanned, with size, modified time and
  sniffed type. It is cached per import and rebuilt by a **rescan** (on request, and at run start).
- **Entry**: one unit of evidence with a fixed identity: a **file** (`{ source, path }`, the path
  relative to the source, NFC) or a **row** (`{ sheet, key }`, see "Row keys").
- **Sheet**: a CSV, TSV, XLSX, XLS or ODS file in a source, read as rows. A sheet is never a file entry.
- **Group key**: the text of the pattern's `identifier` group, NFC, optionally case-folded. Files
  with one group key form one *file group*.
- **Record**: one resource the import proposes to write: an **item**, a **media**, or an **item
  set**. Each file in a kept file group is a media record under that group's item record.
- **Slot**: one property of a record: `sets`, `template`, `class`, `owner`, `visibility`, `sites`,
  `mediaOrder`, `ingester`, `mediaSource`, `itemKey`, or a property term (`dcterms:title`).
- **Source ref**: where a slot's value comes from: a pattern group, a folder level, a sheet column,
  a file tag, a file fact, or a constant.
- **Rule**: the pattern, the sheet plans and the slot rules.
- **Decision**: a correction keyed by an entry. Decisions apply after the rule, in list order; a
  later decision on the same target wins.
- **Orphan**: a decision whose entry is not in the evidence index, or no longer lands in a record of
  the kind it targets. Orphans are listed and not applied. They are never dropped.
- **Flag**: a finding about a value, an entry, a record or the plan, with a *kind* and a *policy*.
- **Action**: what records do to the install: `create`, `append`, `revise`, `update`, `replace`,
  `delete`.
- **Match**: finding the existing resource a record acts on, by a key slot within a scope.
- **Touched**: an imported resource changed by anything but its import after the import wrote it.
- **Before-image**: the stored state of a resource as it was before an import changed it.
- **Digest**: a hash of the derived model that Check shows and Run must see again.

## Evidence

- **Walk.** Each folder source is walked from its path. Symlinked folders are not followed, dot
  files and dot folders are not entries, and file names that are not UTF-8 are decoded as cp437
  (ZIP origin) or Latin-1 and flagged `name-encoding`. Nothing is dropped silently: the counts of
  symlinks, dot entries and decoded names are anomalies.
- **Index.** The scan writes the evidence index. Previews read the index, never the disk, so a
  preview costs the same on a 500,000-file root once scanned. A rescan runs as a job when the
  source holds more than 20,000 entries, else inside the request.
- **Media type.** Each file's type is sniffed from its bytes (first 8 KB) by `omeka-media`. A file
  whose type or extension the install's file-validation settings refuse is flagged `not-media`.
  `format-mismatch` marks a file whose extension disagrees with its sniffed type.
- **Bytes.** No reader loads a whole file over 64 MB into memory. EXIF reads seek; the store takes
  streams.

## Sheets

- **Read options**: encoding (`auto` reports its guess and a confidence), delimiter (`auto`, `,`,
  `;`, tab, `|`, `:`, space), quote (`"`, `'`, none), header line (any line), trim. CR, LF and CRLF
  line ends all parse. A quote that does not close, or text after a closing quote, flags
  `cells-count` on that row with the raw line; the reader never shifts later rows.
- **Encodings decoded**: UTF-8 (BOM dropped), UTF-16 LE/BE (BOM or detected), Windows-1252,
  ISO-8859-1. A detected encoding with no decoder (Shift-JIS, ISCII, MacRoman) gives the blocking
  sheet flag `encoding-unsupported` that names it.
- **Columns** are keyed by position and header: `{ index, header }`. A duplicate or empty header is
  flagged on the sheet and stays mappable by index. Headers starting with `#` are never mapped.
- **Short and long rows**: missing cells are empty; extra cells are kept as unmapped values. Both
  flag `cells-count`, default policy `leave`.
- **Counts** on the Sources tab are computed after the repairs the plan turns on, and exclude the
  lines above the header.
- **Row keys.** A row's key is the value of the sheet's key column (its join column, else its item
  key column), NFC and trimmed, plus `#n` for the n-th row with that value. A sheet with no key
  column keys rows by line. When a sheet's bytes change (the plan stores each sheet's hash),
  decisions keyed by line become orphans; decisions keyed by value keep their rows.

## The derive

`derive(index, sheets, rule, decisions, catalog) -> Model` is pure. The order is fixed:

1. **Group files** by group key. A file the pattern does not match is an *unmatched entry*. Only
   files with a media type are candidates for the example the admin offers.
2. **Apply `move` decisions.** A file joins the group of another file, starts a group of its own
   (its own path is the group key), or leaves.
3. **Join sheets.** An item row joins a file group when its join cell equals the group key (or, for
   a `fileName` join, when the cell names one of the group's files), after the join's
   normalisation: NFC always; optional case fold, leading-zero strip, and separator fold (`_`, `-`,
   `.`, space treated as one). A media row attaches to the item record whose `itemKey` equals its
   item key cell. An item-set row is an item-set record. A second row with the same join key flags
   `duplicate-row` (default `leave`); only the first joins.
4. **Make records.** Each kept file group is an item record with one media record per file. Each
   item row with no file group is an item record with no media (`no-file`). Each media row is a
   media record (a file path in a source, or an ingester and media source).
5. **Resolve slots.** A source ref yields a list of values. `combine: first` takes the first
   non-empty list; `combine: all` takes the union. Values are distinct by `(type, text, lang)`. A
   column ref on a record with no joined row yields nothing. On a single-valued slot (`template`,
   `class`, `owner`, `visibility`, `mediaOrder`, `ingester`, `mediaSource`, `itemKey`) only the first
   value counts and more values flag `many-values`. Column options (split, type, language, private,
   trim) shape values before they are counted. Then `set` decisions replace the slot's values.
6. **Match.** Each record kind has its own key and scope (`action.match`). Zero matches on a
   non-create action: `unmatched` (policy `action.unmatched`). Several: `many-matches`; a `match`
   decision chooses. On `create`, a key that exists in scope flags `exists` (default `leave`).
7. **Flag, report, digest.** Value flags, record flags, anomalies, orphans, and the digest.

All comparisons (group keys, joins, titles, labels, match keys) happen in Rust on loaded values,
never through SQL collation, so SQLite and MySQL answer the same.

### Slot rules a worker must not guess

- **Empty.** A value that is empty after trim is no value. It never creates a set, type or field.
- **Value map.** A slot rule's `map` replaces a value whose text (compared as titles) is a key with
  the mapped text, before the value is used: `AF` → `Artifact` names a template, `Photographs` →
  `Photograph`. A key mapped to `""` drops the value, which is how an item set is turned off.
- **`dcterms:identifier`** of an item record defaults to the group key (or the join cell for an item
  with no files) unless the plan gives the term its own slot rule. Its first value is the item's
  `itemKey` unless `itemKey` has a rule.
- **Sets.** A value names an item set by id, by this import's item-set record (its `itemKey`), or by
  title. Titles compare after trim, NFC and case fold. One match: used. Several: `many-matches`.
  None: a new set is created, open (`is_open = true`), with the record's visibility. A record whose
  every set is off is still a record; turning a set off removes only the membership.
- **Template.** A value names a template by id or label (compared as titles). None: a `newTypes`
  entry with that label; else `unknown-type`, and the record gets `defaults.template`, else the
  install's "Base Resource", else none, which Check states.
- **Owner**: a user id or an email. A global admin may name any user; a site admin only themself.
  `runner` is the user who presses Run (on the CLI, the user given by `--as`).
- **Visibility**: `public` or `private`; `false`, `no`, `off`, `0` and `private` mean private.
- **Media order.** Media sort by `mediaOrder` when set, else by path, with a natural sort (`p2`
  before `p10`). The first media is the item's primary media.
- **Row kinds** in a kind column: `item`, `items`, `media`, `item set`, `itemset`, `item sets`,
  `itemsets`, case-insensitive. Other values flag `unknown-kind` (default `leave`).
- **New types from the mapping** get one field per term that a record using the type writes;
  `dcterms:title` is required (`foaf:name` when the class is `foaf:Person`).
- **New fields.** A slot rule may name a term in `newTerms`; the run creates it in the `local`
  vocabulary. Its name in the plan is `local:` plus the lower camel case of its label (letters and
  digits of any script). Two labels that give one name are refused at the boundary. The stored field
  is found by its label, else made: an English label keeps the name of the plan, and a label with
  other letters gives an ASCII name, such as `local:field2`, because Omeka S reads no other term.
- **Dates.** `date-form` applies to values of the nine Dublin Core date terms and of template
  fields whose data type is a date. A value that is not EDTF level 0–1 is kept as written and
  flagged; an EDTF value is stored as written.
- **GPS** values are decimal degrees to 6 places, `lat, lon`, a literal.

### Decisions

```ts
type EntryRef = { file: { source: string; path: string } } | { row: { sheet: string; key: string } };
type Decision =
  | { kind: 'move'; file: EntryRef; to: { with: EntryRef } | 'own' | 'leave' }
  | { kind: 'leave'; entry: EntryRef }                       // leave the record that holds it out
  | { kind: 'set'; entry: EntryRef; target: 'item' | 'media' | 'itemSet'; slot: SlotName;
      values: DecisionValue[] }                              // [] clears the slot
  | { kind: 'match'; entry: EntryRef; target: 'item' | 'media' | 'itemSet'; resource: number | null }
  | { kind: 'flag'; entry: EntryRef; flag: FlagKind; slot: SlotName | null; policy: FlagPolicy }
  | { kind: 'pair'; row: { sheet: string; key: string }; file: { source: string; path: string } };
interface DecisionValue { type: ValueType; text: string; lang: string | null; label: string | null }
```

A decision targets the record of `target` kind that holds the entry: for a file, its media record
(`media`) or its group's item record (`item`). A row entry targets the record the row made. When two
decisions on different entries of one record set the same slot, the later one in the list wins and
the anomaly `decision-overlap` lists them.

A series may also hold `corrections`, which the proposer writes from the person's clicks on the
Structure screen. They are of three kinds only:

```ts
type Correction =
  | { kind: 'join'; file: FileRef; with: FileRef }   // read as a `move` of `file` with `with`
  | { kind: 'pair'; row: RowRef; file: FileRef }     // read as a `pair`
  | { kind: 'leave'; row: RowRef };                  // read as a `leave` of the row
```

The derive reads every series' corrections as decisions, in plan order, ahead of `decisions`, so a
person's own decision on the same file or row wins. A row names a list of its own series; the
boundary refuses one that does not. A correction whose file or row is gone is an orphan. In the
model, a decision keeps its index in `decisions`, and a correction is numbered after them, in plan
order. The member is left out when a series has none.

## The plan (stored JSON, sent by the admin)

camelCase, parsed at the boundary, unknown members refused. The server reads `version: 2` and
`version: 3`, and answers and stores only `version: 3`. A v1 plan is not parsed: v1 imports stay readable as history, and `copyFrom` a v1
import answers 409 `v1Plan`.

A v3 plan holds the archive as a tree. A **series** is a leaf: the files under its folders, grouped
into items by its own pattern, described by its own lists and slot rules. A **set level** puts
every item of every series under it into one item set. A **free set** takes every item of the
import. Omeka item sets are flat, so the tree orders the sets on screen and never nests them.

```ts
interface ImportPlan {               // v3
  version: 3;
  sources: SourcePlan[];
  structure: { levels: Level[]; freeSets: SetSource[] };
  action: ActionPlan;
  defaults: { visibility: 'private' | 'public'; owner: 'runner' | number; sites: number[];
              template: number | null };
  flags: Partial<Record<FlagKind, FlagPolicy>>;   // a missing kind uses its default
  decisions: Decision[];
  newTypes: NewType[];
  newTerms: Array<{ label: string }>;
  anomalies?: AnomalyAnswers;
  simple?: Record<string, unknown>;   // admin state, keyed by level id, never read
}
type Level =
  | { kind: 'set'; id: string; set: SetSource; levels: Level[] }
  | { kind: 'series'; id: string; set: SetSource | null;
      scope: 'all' | Array<{ source: string; folder: string }>;   // folder '' = the whole source
      grouping: { pattern: string | null; caseFold: boolean };
      example: Example | null;          // admin state, never read by the server
      lists: SheetPlan[];               // sheet ids stay unique across the plan
      slots: Slots };                   // never an item.sets rule
type SetSource =
  | { id: number }                                      // the install's set #id
  | { title: string; description: string | null }       // the set with this title, made when missing
  | { each: { sources: SourceRef[]; combine: 'first' | 'all'; map?: Record<string, string>;
              names: 'title' | 'id' | 'key' | 'text' } };   // one set per value
type SourcePlan = { id: string } & ({ kind: 'folder'; root: string; path: string } | { kind: 'staging' });
interface SheetPlan {
  id: string; source: string; file: string; hash: string | null;
  read: { encoding: 'auto' | Encoding; delimiter: 'auto' | string; quote: '"' | "'" | 'none';
          headerLine: number; trim: boolean; sheetName?: string | null };  // workbook sheet; absent = first visible
  rowKind: 'item' | 'media' | 'itemSet' | { column: ColumnRef };
  join: null | { on: 'identifier' | 'fileName'; column: ColumnRef;
                 normalize: { caseFold: boolean; leadingZeros: boolean; separators: boolean } };
  itemKey: ColumnRef | null;              // for media rows: the column naming their item
  columns: Array<{ column: ColumnRef; options: ColumnOptions }>;
}
type ColumnRef = { index: number; header: string };   // index wins; header is checked and shown
interface ColumnOptions { split: string | null; type: ValueType; lang: string | null; private: boolean }
type Encoding = 'utf-8' | 'utf-16le' | 'utf-16be' | 'windows-1252' | 'iso-8859-1';
type ValueType = 'literal' | 'uri' | { resource: 'identifier' | 'internalId' } | { dataType: string };
type SlotName = 'sets' | 'template' | 'class' | 'owner' | 'visibility' | 'sites' | 'mediaOrder'
  | 'ingester' | 'mediaSource' | 'itemKey' | Term;
type Slots = { item: SlotRules; media: SlotRules; itemSet: SlotRules };
type SlotRules = Partial<Record<SlotName, { sources: SourceRef[]; combine: 'first' | 'all';
                                            map: Record<string, string> }>>;   // value map, below
type SourceRef =
  | { from: 'group'; name: string }
  | { from: 'folder'; level: number | 'path' }       // 1 = the top folder under the source
  | { from: 'column'; sheet: string; column: ColumnRef }
  | { from: 'tag'; tag: TagId; files: 'first' | 'all' | { part: string } }
  | { from: 'file'; fact: 'name' | 'path' | 'size' | 'format' }   // format = the sniffed type
  | { from: 'constant'; value: string };
type TagId = 'DateTimeOriginal' | 'Artist' | 'Copyright' | 'ImageDescription' | 'GPS' | 'Model'
  | 'File name' | 'Folder' | 'Size' | 'Pixel dimensions' | 'Format'
  | 'IPTC By-line' | 'IPTC Caption-Abstract' | 'IPTC Keywords' | 'IPTC Object Name'
  | 'IPTC Date Created' | 'IPTC City' | 'IPTC Country' | 'XMP dc:title' | 'XMP dc:description'
  | 'XMP dc:creator' | 'XMP dc:subject' | 'XMP dc:rights' | 'XMP photoshop:DateCreated'
  | 'XMP lr:hierarchicalSubject';   // tag kinds on the wire: exif, iptc, xmp, file
interface ActionPlan {
  action: 'create' | 'append' | 'revise' | 'update' | 'replace' | 'delete';
  match: Record<'item' | 'media' | 'itemSet', { key: Term | 'internalId'; scope: Scope }>;
  unmatched: 'create' | 'leave';
}
type Scope = 'importSets' | 'all' | { sets: number[] };
type FlagPolicy = 'keep' | 'repair' | 'leave';
interface NewType { label: string; from: 'mapping' | { starter: StarterId }; class: string | null }
```

A v2 plan has `grouping`, `example`, `sheets` and `slots` at the top, where v3 has `structure`.
Every other member is the same.

**Which files a series takes.** A file goes to the series whose scope folder is the longest prefix
of its path in its source. A folder is a prefix of whole names only: `Letters` takes
`Letters/a.jpg` and not `LettersX/a.jpg`. `all` is the shortest prefix. The series pattern matches
the path inside the scope folder, so a pattern never repeats its folder. A folder level in a
source ref (`{ from: 'folder', level: 1 }`) still counts from the source.

**Outside.** A file in no series' scope is outside the structure. It makes no record, and the
preview lists it as left out with the reason `outside`. It raises no file flag (`name-encoding`,
`not-media`, `listed-not-media`, `format-mismatch`): its one reason is `outside`. A `move … own`
decision on an outside file is an orphan with the reason `outside`, because no series' rules could
describe it. A `move … with` puts it into the target group's series.

**An item's sets**, in order: the set of each set level above its series, top first; the set of
its series; the free sets. A source given twice counts once. A `set` decision on `sets` replaces
the whole list. What a value names comes from its shape, never from its text:

- `title` finds the set whose title compares equal (trim, NFC, case fold). With none, the run makes
  it, with the source's description. With two, it flags `many-matches`. It never reads a title as
  an id, so a new set titled "2018" can be made.
- `id` is the install's set with that id. An id that names no set flags `unknown-set`, default
  `keep`: the item is made without that set. With `leave`, the item is left out.
- `key` is the item key of one of this import's item-set rows. A key no row has also flags
  `unknown-set`.
- `text` is v2's reading: an id that exists, then a record key, then a title. Only the lift writes
  it.
- A `set` decision's value names a set by its type: an internal-id value is an id, a literal is a
  title.

**The lift.** A v2 plan is lifted on every read into one series with id `all`, set `null` and scope
`all`, so it groups and joins exactly as v2 did. Its `slots.item.sets` rule becomes the one free
set, with `names: 'text'`. Its Simple state, flat in v2, becomes the state of that series
(`simple.all`). Retry and undo of a v2 import run on the lift.

**Version 3 on the wire.** Every route answers a plan as v3: `plan` and `ranPlan` of an import, and
the plan a save, a list upload or a pairs edit stored. A draft stored as v2 is answered as its
lift and stays stored as v2 until the next save, which stores v3. A done import keeps its stored
v2 `ranPlan` and is answered with its lift. A stored plan the boundary refuses, such as a v1 plan,
is answered as stored. A record key of a group item is `group:<key>` with one series and `group:<series>/<key>` with
several.

**The list round trip in a plan of several series.** `template.csv` and the list upload take
`?series=<level id>`. A plan of one series may leave it out. With several series and none named,
both answer 400 with code `seriesNeeded`. A name no series has answers 400 with code
`unknownSeries`. Both carry `series`, the plan's series ids. The template lists that series' items
only, and the list joins only that series' groups. A list's `[sets]` column makes one more free set
with `names: 'title'`; it gives nothing to an item of another series. With `?replace=<sheet id>`
the upload takes the place of that uploaded list of the series (same sheet id, columns, rules and
free set), and the old staged file is deleted. An id that names no uploaded list of the series
answers 400 with code `unknownList`, which carries `series` too. Without `replace` an upload is
always a new list, even with the header row of a list the series has: two lists of one template
have the same header.

**On the preview wire**, a member that names a series appears only in a plan of several series, as
a record key does, so a v2 admin reads the answer it knows. `pattern` is the first series' state.
`patterns` is each series' `{ series, pattern }`. A record view has `series`, and a list candidate
has the `series` that holds its sheet. A `sets` value that names an install set by id has that
set's title as its `label`.

The boundary refuses: duplicate source or sheet ids; refs to missing sources, sheets or columns;
`combine: all` on a single-valued slot; slot rules on a `delete` plan; duplicate `newTypes` labels
or labels of existing templates; `newTerms` that collide; path members with `..`, a NUL, a `\`, or
a leading `/`, before or after percent-decoding. For v3 it also refuses: two levels with one id; a
plan with no series; two series with one scope folder, or two with scope `all`; a scope folder in
a source the plan does not have; a series slot rule that reads another series' list; a series
`item.sets` rule; a `title` that is empty after trim. A free set may read any series' list.

`importSets` means: for items, the sets this import's records name; for item sets, this import's
item-set records; for media, the media of the matched item.


### Boundary details (settled from P3-plan, 2026-10-20)

- `headerLine` is 1-based; `ColumnRef.index` is 0-based (position in the row).
- `delimiter` is one of `auto`, `,`, `;`, tab, `|`, `:`, space.
- A path member is refused when it has an empty segment (`a//b`), a `.` segment or a trailing `/`,
  so each file has one identity.
- Row keys are cell values: stored NFC and trimmed, never checked as paths.
- A policy given for a blocking kind is ignored.
- A `newTypes` label that an existing template has is refused on save (`refuse_existing_labels`,
  fed by the caller) and flagged `type-exists` on Check when the template appeared after the save.
- Case fold is lower-casing after trim and NFC (no full Unicode case fold; `ß` stays `ß`).
- Duplicate or empty headers are sheet notes, shown as anomalies; they are not a flag kind.
- Row keys: with a key column every key is `value#n` (`#1` included; an empty cell keys as `#n`);
  without one, the line number. A line whose cells are all empty is not a row.
- Extra cells that are all empty (a trailing delimiter) are dropped without a flag.
- Decisions that name missing sources or sheets are orphans, not refusals, so a plan that drops a
  source can still be saved.


### Derive details (settled from P3-derive, 2026-10-20)

- A null pattern makes every file an unmatched entry; sheets still make records.
- A `move … own` group never merges with a pattern group of the same text.
- `leave` on a file leaves its item record; on a row, the record the row made or joined.
- `importSets` for items and item sets is the union of existing sets any record of this import
  names; for media, the media of the matched item.
- `duplicate-row` also fires when two cells join one group; with `keep` the duplicate row is a
  record of its own. A kept media row that names a file is a second media record of that file,
  under the item of the first. `unknown-kind` with `keep` reads the row as an item.
- A media row finds its file through a `fileName` join only; an `identifier` join on media rows is
  ignored. A media row whose item key names no item flags `unmatched`.
- `many-matches` with `keep` takes the lowest id. Match keys compare NFC and trimmed, no case fold.
- The value map applies after `combine`: a value mapped to `""` turns the slot off, it does not
  fall through to the next source. Two map keys that fold to one title are refused on save.
- Split pieces are trimmed silently; `space-at-ends` applies to unsplit values only.
- A tag rule with `files: first` reads the first file in media order; media slots resolve first.
- `encoding-suspect` with `repair` acts as `keep` until the sheet is read with another encoding.
- `empty-required` for a starter type uses the starter's fields (P3-wire passes them in the
  catalog).
- `map` may be missing in a stored plan and then means empty.


### Write details (settled from P3-writes, 2026-10-20)

- Slots have three states: unmapped, mapped and empty, mapped with values. `append` writes no
  single-valued slot (it adds sets and sites); `revise` writes slots with values; `update` writes
  every mapped slot (empty clears); `replace` also clears unmapped template, class, owner, sets and
  sites, and keeps visibility (the run always maps owner and visibility from the plan defaults).
- `update` and `replace` also write the default item type, owner and visibility (upstream writes
  the form's defaults on every action); `revise` writes only slots with values (a deliberate
  difference: it never turns public items private). A `delete` run makes no new fields, types or
  sets, and deletes media, then items, then item sets.
- Append compares values by term, type, text and language (a URI by its URI, a link by its id).
- Removing a value removes its annotation; a restore makes the annotation again.
- The title is recomputed on every write, as upstream's title hydrator does.
- Pass-two link writes update the ledger row's `written` time, so the import's own link writes
  never count as touching its own records.


### Wire details (settled from P3-wire, 2026-10-20)

- A 409 answers the error document plus `code` (`stale`, `notDraft`, `v1Plan`, `typeExists`,
  `changed`, `blocked`, `nothing`, `confirm`, `busy`, `cannotRun`, `cannotUndo`, `notRunning`) and
  the members the admin needs (`revision`, `digest`, `blocking`, `deletes`, `status`, `importId`).
  A plan the boundary refuses answers 400.
- Run always rescans in the request; the scan route uses a job past 20,000 entries.
- The digest depends on who checks (a site admin's catalog holds only that admin as owner).
- History answers `{ total, page, perPage, items }`, 25 per page by default, at most 500.
- The sheet cache holds at most 16 reads and 128 MB.
- Walk anomalies per source live in `romeka_import_scan (import_id, source, anomalies, error,
  token)`, not in the entry table (0006 amended before it ever left the branch).
- Run starts with the revision it derived from (`start_run(id, revision)`), so a save between the
  derive and the start answers `changed`.
- The index loader reads entries unordered (`EntryRepo::all`) and sorts in Rust; no path index.


### What the admin screens need at scale (revised 2026-10-20 after user review)

Rule: the server states facts it can compute exactly, never a guess about meaning. No side-word
lists, no edit-distance matching, no name-similarity pairing. Where meaning is needed, the person
supplies it (marks an example, maps values, pairs a row) or fills in a list.

The admin never draws more than about 1,000 elements: it reviews **groups of records that share
facts**, pages lists 50 rows at a time, and acts on whatever a filter selects. The server answers:

- **`shapes`** preview section: records grouped by exact facts only: file-count bucket (1, 2, 3,
  4–6, 7+), top folder, the media types present (image, PDF, audio, video, other), whether the
  pattern matched, and whether a list row joined. Each group: a count, three sample records (a
  seed in the request draws others), and `odd: bool` (under 2% of records, or 7+ files). Groups
  are described by their facts ("2,104 items have 2 files, both images, and a row in your list"),
  never by inferred meaning. The pattern's `part` and `page` groups, when the person marked them,
  are facts too and may split groups.
- **Histogram** of files per record in the same buckets.
- **Cause samples**: `flags` adds, per kind and slot, a count and three sample records.
- **Identical files**: files of equal size and equal SHA-256 (hashed only when sizes collide), an
  anomaly with a count and the pairs. No name heuristics.
- **Unpaired lists**: list rows that name no file of the import (a row whose file the install
  refuses is its `listed-not-media` flag's) and files whose item has no row of its own or on its
  media, each paged and sorted by name, with `items`, the number of items those files are in, so
  the person pairs them by hand (`pair` decision) with a searchable picker.
- **Values with counts** for text slots that name things (template, sets, class): each distinct
  value after trim, NFC and case fold, with its record count. Equal-after-fold values are one value
  ("Letter" and "letter"); anything else ("Letters", "पत्र") is a separate value the person can map
  with `SlotRule.map`.
- **Filters** on `records`: group, folder, item set, item type, file-count bucket, flag kind and
  slot, left out or not, text in any slot. On `entries`: `kind` (`file` or `row`), `sheet` (the
  rows of one sheet; files are then never in the answer), used or not, reason not used, folder,
  text. On sheet rows: paired or not.
- **Changes to many records** name the records they hit: `{ kind: 'many', entries: EntryRef[],
  change: Decision-without-entry }`, applied in list order. After a rescan, records that match the
  filter the change came from but are not in `entries` are counted on Check with an answer to
  extend the change (the request carries the filter; the plan stores the result).
- **Answers to anomalies** live in the plan as `anomalies: { identical: 'keepOne' | 'keepAll',
  unmatchedFiles: 'leave' | 'own', itemsWithoutRow: 'keep' | 'leave' }` (defaults `keepOne`,
  `leave`, `keep`), so they carry over to new files after a rescan. `keepOne` keeps the file a list
  row names, else the first by path.
- **Simple's screen state** lives in the plan as `simple`, an object the server keeps and never
  reads; absent is not written. The marked example stays in `example`.
- Left-out reasons gain `identical` (a copy left out by `keepOne`) and `noRow` (an item with no list
  row under `itemsWithoutRow: leave`). `own` applies only when the pattern compiles.
- **Name words**: for a path given in the request (the server never reads `example`), the words found at each place of the names with their
  counts (exact text), so the person ticks the part that changes.
- **Column matches**: for each list column, how many cells exactly equal a group key or a file
  name, so the join column is chosen by a count shown on screen.
- **List candidates**: every list file the scan found in a folder source, read as Simple adds one
  (automatic options, through the sheet cache), best paired first, then by path. Each has `inPlan`
  (the plan sheet that reads it, or `null`), `read` (`"ok"` or `{ error }`; a list that does not
  read never fails the preview), `rows`, `columns`, `best` (the column and join, `fileName` or
  `identifier`, that pair the most rows exactly, with `pairedNormalized`, the same count with every
  join fold on), `grain` (for a `fileName` best: the item groups more than one row meets, and the
  rows that name another file of a group already named) and `overlaps` (the other lists that pair
  some of the same groups, with the count). Nothing enters the plan.
- Cells of the downloaded list that start with `=`, `+`, `-`, `@`, tab or CR get a leading `'`
  (one more when one is already there); the read of a stored list drops one `'` in bracketed
  columns and in the Identifier column (then keys the rows again), so the round trip is exact and a spreadsheet never runs a formula.
- Downloaded-list headers for the three slots are `Item sets [sets]`, `Item type [template]`,
  `Visibility [visibility]`.
- **Pairs list round trip** (more than 30 unpaired rows): `GET …/pairs.csv` answers the unpaired
  rows (`Row [sheet:key]`, the row's own cells, and an empty `Files` column, formula-guarded).
  The row address is `<sheet>:<row key>`. `POST …/pairs` (multipart, one file) reads the list back
  and adds one `pair` decision per filled `Files` cell whose text exactly equals the name or path of
  one file of this import that sits in an item. It answers `{ added, already, unmatched, unmatchedTotal,
  import }`. `added` counts the new decisions, `already` the cells whose pair the plan holds,
  `unmatched` the first 200 cells that made no pair as `{ row, text, why }`, `unmatchedTotal` all
  of them, and `import` the import with its new plan and revision. `why` is one of `noRow` (the row
  address names no row of this import), `noFile` (the text is no file name or path), `manyFiles`
  (several files have that name; write the folder too) or `noItem` (the file is in no item, so a
  pair would join nothing). Others are reported, not guessed. A list without the `Row` or `Files`
  column answers 400, and an import that has started answers 409 `notDraft`. One row takes one file;
  naming several files in one cell needs a separator and is not built.
- **Run progress** carries records done, records total and seconds left from the rate so far. No
  email: the page says the run goes on if the person leaves.

### The list round trip (2026-10-20, user)

A person can describe items in a spreadsheet they fill in themselves:

- `GET /api/romeka/imports/{id}/template.csv?columns=<term>,<term>…` answers one row per item
  record (of the `?series=` series in a plan of several, "The plan"), in record order: `Identifier`, `Files` (the record's file names, `|`-separated), then one
  column per chosen property, prefilled with the record's current values (`|` between values).
  Headers read `Label [prefix:local]` (e.g. `Title [dcterms:title]`) so the upload maps itself.
  UTF-8 with a BOM, so Excel opens Devanagari correctly. Columns the person may choose: any
  property of the install, plus item set, item type, visibility.
- `POST /api/romeka/imports/{id}/sheets` (multipart, one file, at most 50 MB; `.csv`, `.tsv`, `.xlsx`,
  `.xls` or `.ods`, by the file name's extension; a workbook must also sniff as one) stores the file in the import's staging and adds a `SheetPlan` joined on
  `Identifier`, columns mapped from the bracketed terms, `|` as each column's split. Columns
  without a bracketed term stay unmapped for the person to map.
- A filled list counts as evidence like any sheet: its values win over file tags by default
  (`combine: first`, list first).

### Simple and Advanced (2026-10-20, user; steps since P5, 2026-10-22)

The admin has two modes over one plan, switchable at any time without losing work. Both show
one tree of the archive: the archive, its set levels, each folder that makes items (a series),
the folders left out, and the lists no folder uses. The mode switch keeps the selected node.

- **Simple** has three steps: Structure, Check, Add. Structure shows the proposal
  (`preview/proposal.rs`) as that tree. The inspector of a node asks its questions (items, list,
  what a row describes, set, item type), each with the suggestion, the rival and their counts. A
  click sends an edit, and the proposer answers with a new proposal. "Use this structure" saves the
  proposal's structure into the plan. Where each column goes, filling in a list, pairing by hand
  and every file open from a folder's node.
- **Advanced** is the rule zoom of the same tree. The archive node holds the sources, the files,
  the groups by facts, the defaults and the free sets. A series node has five sections (which
  files, items, lists, fields, set), each one fact line until opened. A write that the proposal
  offers sends Simple's edit; any other write adds an `own` edit, so the series is "written by
  you" and the proposer keeps it as written (`advanced/writes.ts`). Problems, Existing items,
  Changes, Items and Run are steps of their own.
- **A list the proposal chooses** is read as "Use this list" read it: each column whose header is
  a field's label goes into that field (`Catalog::field_labeled`, the first field the install
  made with that label), split as its cells suggest. A list the plan already holds keeps the
  person's columns and rules.
- The old addresses of Simple's steps (`found`, `example`, `list`, `where`) and Advanced's screens
  (`files`, `lists`, `fields`) open Structure at the question or section each one held.

### Run details (settled from P3-run, 2026-10-20)

- An item and its media share one transaction; each media's bytes are stored first, so a refused
  or unreadable file fails only that media record. Retry skips per record key.
- Prelude ledger keys: `term:<label>`, `type:<label>`, `set:<folded title>`. The `local`
  vocabulary (namespace `urn:romeka:local#`) is created on first need and is not in the ledger.
- Files over 64 MB are sniffed from 8 KB, hashed and streamed; they get no thumbnail yet (P8).
- left.csv columns: `kind,source,path,record,#reason`.
- A killed worker can leave the bytes of the record it held; `romeka media sweep` removes them.
- The job derives from the index the run route scanned; the route compared the digest.


### Undo details (settled from P5-undo, 2026-10-20)

- Touched reasons: `edited` (for a media also a note on it), `linked`, `mediaAdded`, `membersAdded`, `laterImport{import}`,
  `inUse` (a template or field used outside the import), `itemKept` (the media's item is kept),
  `memberKept` (the set holds a kept item).
- An item the import made and its media are one unit: what touches one of the media keeps the item, for
  the same reasons, and so every media of the import in it (`itemKept`). They are judged once together and
  deleted in one transaction, or none of them. `force` on the item covers its media; `force` on one media
  takes that one out of the question. In an item from before the import each media is judged alone, and
  so is a media that somebody moved to another item.
- `onPage`: a page block shows the created item or media, as an attachment or in the settings of a block
  of this product. An import never makes such a use. Old versions of a page and the results of a
  stored search do not count.
- A delete looks again at what the undo judged by, in its own transaction, with the record locked.
  When something changed, nothing is deleted and the record is judged again. The stored files of a
  media, or of all media of an item, go after that transaction; a worker killed between the two leaves
  bytes that `romeka media sweep` finds. A forced item is judged again too and then goes; the forced
  delete of anything else does not look.
- An undo that keeps anything ends **`partly_undone`** (a new status), not `undo_failed`; a later
  undo with `force` can finish it. `undo_failed` means an error.
- The before-image also holds the resource's `modified`, and a restore puts it back, so undoing a
  later import does not make an earlier import's resources look edited.
- The stop route also stops an undo, after the item in hand and its media; a stopped undo ends `undo_failed` with `stopped: true`.
- Undo orders rows by rank, kind and id, never by written time.
- Forcing a template or field deletes other resources' values of it; the confirmation says so.
- Times are whole seconds; an edit in the same second as the import's write is not seen.
- `modified` now also moves on media reordering, site item pools, site item-set lists and batch
  updates (docs/compat.md records the divergence).

## Values

A written value is `{ type, text, lang, label, isPublic }`:

- `literal`, with `lang` from the column, the decision, or none.
- `uri`: a cell `http://x.org/a Label` gives URI and label (upstream's rule).
- `resource`: names another resource by identifier (in the match scope, then among this import's
  records) or by internal id. Links to this import's own records are written in a second pass after
  every record exists, each pass-two write recorded in the ledger; cycles are allowed. Unresolved
  after both passes: `link-missing` (default `keep` as a literal).
- `dataType`: any data type the install knows, with that type's validation as flags.

`split` cuts a cell into values (upstream has one separator per import; v2 has one per column).

## Flags

Policies: `keep` writes the value or record as it is; `repair` applies the reader's automatic repair
(trim for `space-at-ends`, re-decode for `encoding-suspect` when the sheet's encoding is changed);
`leave` leaves the value, entry or record out. Only the blocking kinds stop a run; they are the
ones that would write broken data or have no defined result.

| Kind | On | Default | Blocking |
| --- | --- | --- | --- |
| `empty-required` | value | keep | no |
| `date-form` | value | keep | no |
| `space-at-ends` | value | repair | no |
| `encoding-suspect` (U+FFFD, or text that round-trips as 1252 mojibake) | value | keep | no |
| `name-encoding` | entry | keep | no |
| `cells-count` | row | leave | no |
| `no-file` | item record, or a media row (create import, `fileName` join, no item key, names no file: no record is made). Not raised on an item whose every file a file flag left out: that flag already counts it | keep | no |
| `not-media` | file | leave | no |
| `listed-not-media` (a file a list row names that the install refuses; detail is the row key and the extension) | file | leave (only policy: the run's ingest refuses it again) | no |
| `format-mismatch` | file | keep | no |
| `exists` | record | leave | no |
| `unmatched` | record | `action.unmatched` | no |
| `many-matches` | record | leave | no |
| `many-values` | value | keep (first) | no |
| `link-missing` | value | keep | no |
| `unknown-type` | record | keep | no |
| `unknown-set` (a `sets` value that names a set by id, or a row by key, that is not there; keep makes the item without that set) | record | keep | no |
| `unknown-kind` | row | leave | no |
| `duplicate-row` | row | leave | no |
| `unknown-term` | plan | — | yes |
| `template-missing` | plan | — | yes |
| `type-exists` | plan | — | yes |
| `encoding-unsupported` | sheet | — | yes, for that sheet |
| `owner-not-allowed` (the plan's default owner is not a user the runner may name: any user for a global admin, only themself for anyone else) | plan | — | yes |
| `sheet-unread` (missing, over 64 MB, or no header line) | sheet | — | yes, for that sheet |
| `unknown-owner` (owner value names no user) | record | keep (default owner) | no |
| `unknown-class` (class value names no class) | record | keep (no class) | no |

**Anomalies** are shown on Check and are not flags: records whose files span folders; records with
more than 4 times the median file count and more than 5 files; identifiers that exist in the install
outside the match scope; unmapped columns; orphans; `decision-overlap`; entries no record uses;
symlinks, dot entries and decoded names skipped by the walk; sheets whose bytes changed since their
hash was stored.

## Actions

The action is one per import (upstream parity). Each record kind follows it.

| Action | Values | Media | Sets, sites | Template, class, owner, visibility |
| --- | --- | --- | --- | --- |
| `create` | written | the record's media created | added | from slots |
| `append` | added (distinct by type, text, lang) | the record's new media added | added | unchanged |
| `revise` | each slot with values replaces that term's values; an empty slot leaves it | new media added | replaced when the slot has values | replaced when the slot has values |
| `update` | each mapped slot replaces that term's values; an empty slot clears it | new media added | replaced | replaced |
| `replace` | every value removed, then the slots written | new media added; existing media kept | replaced | replaced |
| `delete` | — | the matched resource and its media deleted | — | — |

No action except `delete` removes a media file, so every action except `delete` is undone by its
before-image plus deleting the media it added. `delete` is not undoable; the run requires `confirm`
equal to the number of resources it deletes.

## Lifecycle and the ledger

Statuses: `draft` → `running` → `done` | `run_failed`; `done` | `run_failed` | `undo_failed` |
`partly_undone` → `undoing` → `undone` | `partly_undone` | `undo_failed`. A dead job (no heartbeat for 2 minutes, or its job row ended)
is recorded on the first read as `run_failed` or `undo_failed`.

- **Frozen plan.** Run start copies the plan into `ran_plan`. A non-draft import's plan cannot
  change; edits go into a copy.
- **Digest.** Check returns the digest of the model it shows. Run takes the digest, rescans and
  derives again, and answers 409 `changed` if they differ. One run at a time install-wide, started
  in one locked transaction (SQLite `BEGIN IMMEDIATE`, MySQL `SELECT … FOR UPDATE`).
- **Per record.** Each record commits on its own, with its ledger rows (`romeka_import_resource`
  with the record key and the time written) and, for a changed resource, its before-image, in one
  transaction. Bytes reach the store before the commit and are removed if it fails. A record that
  fails is listed in `summary.failures` as `{ record, key, detail }` with a translatable key; the
  import ends `done` when any record committed, `run_failed` when none did.
- **Playable copies.** After its last record the run records for each created audio, video or image
  whether it needs a copy that a browser can play. The import is `done` after that. The run beats and
  reads the stop request meanwhile, and a run that goes on decides only what is not decided.
- **Stop.** `POST /imports/{id}/stop` sets `stop_requested` (no heartbeat); the job stops after the
  record in hand and the import ends `run_failed`, so it can be retried or undone.
- **Retry.** A `run_failed` import, or a `done` import whose `summary.failures` is not empty, runs again from `ran_plan` against a rescan. Records whose key
  is in the ledger are skipped, so retry converges. Records with no stable key cannot be told
  apart: media rows and item-set rows get a key from their row key, files from their entry.
- **Copy.** `POST /imports { copyFrom }` makes a draft with the plan (decisions kept; those that no
  longer match evidence become orphans). Staging is not copied; files uploaded again under the same
  paths reattach their decisions.
- **left.csv** is written to the store when a run ends (`imports/<id>/left.csv`): the left-out and
  failed entries with `#reason`. It no longer depends on the folder staying put.
- **Undo** acts on one import that is `done`, `run_failed`, `undo_failed` or `partly_undone`, and
  never on one whose ledger records a delete. Order: restore changed
  resources from before-images; delete created media; delete created items; delete created item
  sets, templates and properties that nothing else uses. For each resource:
  - not touched: deleted (created) or restored (changed), through the API write paths;
  - touched: kept and listed with what touched it, unless `force` names it or says `all`. A forced
    restore loses the later change, which the confirmation states.
  - already gone: skipped and reported.
- **Touched** means, after the ledger row's written time: `modified` is later; a resource outside
  this import links to it; media were added outside this import; its set or site membership changed
  outside this import; a later import changed it (named in the kept list). P5-undo verifies that
  every write path updates `modified`, and fixes the ones that do not.
- **Liveness.** `romeka job run` refuses a job whose import heartbeat is younger than 2 minutes.
- **Plan saves** carry the plan's revision; a `PUT` with an old revision answers 409 `stale`.
- The v1 single undo window (`undoable`, `romeka_import_one_undoable`) is removed.

## Arrival

- **Archive roots.** `ROMEKA_ARCHIVE_ROOTS` holds `name=path` pairs separated by `;`. The v1
  `ROMEKA_ARCHIVE_ROOT` stays as the root named `archive`. Paths are made absolute at config load.
  Global admins and site admins may read every root (as v1).
- **Staging.** Each import owns `staging/<importId>/` in the store, never under the public `/files`
  prefix. Uploads use tus 1.0 core (create with `Upload-Length` and `Upload-Metadata`, `PATCH` with
  `Upload-Offset`, `HEAD`); a `PATCH` whose offset is not the stored offset answers 409. The file
  name in metadata passes the plan's path rules. Limits: `import_upload_max_file` (2 GB) and
  `import_upload_max_total` (50 GB per import), counting uploads in progress. Only the import's
  owner and global admins may upload.
- **ZIP.** A job extracts a ZIP into staging. It refuses entries whose normalised path leaves the
  staging area, absolute paths, symlink entries and nested extraction (a ZIP inside stays a file).
  `\` becomes `/`. Names without the UTF-8 flag decode as cp437. A second entry whose name equals an
  earlier one after case fold is renamed with `~n` and flagged. Extraction stops, and the upload is
  refused, when the extracted bytes would pass the import's limit, an entry's ratio passes 100:1
  with more than 10 MB out, or the entry count passes 100,000.
- **Retention.** A sweep deletes staging 30 days after an import reaches `done` or `undone`, 30 days
  after the last run attempt of a failed import, and 7 days after a draft was last saved (`romeka_import.saved`); incomplete
  uploads go after 24 hours and parts no upload row names after 1 hour. `romeka serve` runs the sweep hourly. The draft shows the date. Settings: `import_staging_keep_days`,
  `import_draft_staging_keep_days`.
- **URL sources.** The `ingester` and `mediaSource` slots drive the existing ingesters (`url`,
  `html`, `youtube`, `iiif`, `iiif_presentation`, `oembed`). Every fetch any ingester makes, in the
  import and in the API, goes through one guard: `http` and `https` only; no credentials in the
  URL; the host resolved once, every address checked, and the connection made to the checked
  address; refused ranges are loopback, link-local (incl. `169.254.169.254`), private, CGNAT, IPv6
  ULA and IPv4-mapped forms of these; each redirect (at most 5) checked the same way; also refused: NAT64 and 6to4 forms of refused
  addresses, `fec0::/10`, `0.0.0.0/8`, `192.0.0.0/24`, `198.18.0.0/15`, `240.0.0.0/4`; size capped at
  `import_upload_max_file`; 60 s to connect and between bytes, 1 hour per fetch; the body streams
  into the store (P6-urls). The operator may allow private ranges
  (`import_allow_private_urls`). Check never fetches.

## Storage and file access

- A `Store` trait in `omeka-media` carries every byte: `put` (bytes), `put_stream`, `read`,
  `read_range`, `delete`, `exists`, `list(prefix)`, and `url(path, Access)` with `Access::Public` or
  `Access::Signed { ttl }`. `FileStore` is the first implementation, an S3-compatible store the
  second. Thumbnailing and EXIF read through the trait.
- **Private files.** A file of a private resource is served only to a user who may see it. Locally,
  Caddy's `forward_auth` sends `/files/*` to `GET /api/romeka/files/allow` with the original URI;
  the server percent-decodes once, normalises, refuses traversal, and answers 204 or 403 from the
  session or an API key. The first version keeps no cache; P2-files measures the cost and adds one
  only with invalidation on every visibility, membership and undo write. Private files answer with
  `Cache-Control: private` and `Vary: Cookie`. Every `/files` answer sends `X-Content-Type-Options:
  nosniff`, and HTML and SVG files `Content-Security-Policy: sandbox`. On object storage, originals
  use signed URLs and the thumbnails of public resources public URLs.

## Database access

New import code in omeka-api is generic over `DB: omeka_db::Backend` from the start; the server and
CLI instantiate it with SQLite until P10. All SQL lives in omeka-db. P10 adds instantiation and
dialect work, not a rewrite of the importer.

## Performance

Release build, 7 runs, median, from a warm evidence index: a preview of 10,000 entries within
150 ms and of 40,000 within 600 ms (v1: 105 ms and 529 ms). A scan of 100,000 files within 30 s
on the NVMe. A unit that misses a figure reports it with the profile. The admin's initial JS stays
under the `perf:check` ceiling; a unit that would pass it stops and reports the bytes.

## Wire (romeka-only routes; rows in docs/compat.md)

All need a signed-in global admin or site admin.

| Route | Answer |
| --- | --- |
| `GET /api/romeka/archive?root=&path=` | `{ roots, root, path, entries }` |
| `GET /api/romeka/imports?page=&perPage=` | history, newest first |
| `POST /api/romeka/imports` `{ sources } \| { copyFrom }` | a draft with a default plan, which groups by the name alone: `grouping.pattern` is `^(?:[^/]*/)*(?<identifier>[^/]+?)(?:\.[^./]*)?$`, so names equal but for the ending are one item |
| `GET /api/romeka/imports/{id}` | the import, its plan and revision |
| `PUT /api/romeka/imports/{id}` `{ plan, revision }` | 409 `stale`, 409 unless draft |
| `DELETE /api/romeka/imports/{id}` | drafts only, 204 |
| `POST /api/romeka/imports/{id}/scan` | rescans; `{ jobId }` past 20,000 entries |
| `POST /api/romeka/imports/{id}/preview` `{ include, plan?, records?, entries? }` | sections below |
| `POST /api/romeka/imports/{id}/run` `{ digest, confirm? }` | `{ jobId }`; also a retry |
| `POST /api/romeka/imports/{id}/stop` | 202; the job stops after the record in hand |
| `GET /api/romeka/imports/{id}/undo/preview[?force=all]` | `{ remove, restore, kept, skipped, forced }`, read-only |
| `POST /api/romeka/imports/{id}/undo` `{ force?: Array<{ kind, id }> \| 'all' }` | `{ jobId }` |
| `GET /api/romeka/imports/{id}/left.csv` | the stored file |
| `/api/romeka/imports/{id}/uploads[/{upload}]` | tus 1.0 core |
| `GET /api/romeka/imports/{id}/template.csv?columns=` | the list to fill in, one row per item |
| `POST /api/romeka/imports/{id}/sheets` | multipart, one list at most 50 MB; adds a sheet joined on `Identifier` |
| `POST /api/romeka/imports/{id}/sheets/header` | multipart, one list; `{ header }`, its header row as `sheets` reads it; stores nothing |
| `GET /api/romeka/imports/{id}/pairs.csv` | the unpaired rows as a list to fill in |
| `POST /api/romeka/imports/{id}/pairs` | multipart, one filled list; `{ added, already, unmatched, unmatchedTotal, import }` |
| `GET /api/romeka/starters` | the server's starter list |
| `GET /api/romeka/jobs/{id}/log` | the job's log as text |
| `GET /api/romeka/files/allow` | 204 or 403 |

Preview sections (`include`): `entries` (paged; each with its record and flags), `sheets` (per sheet, `read.workbook =
{ sheet, sheets } | null` for a workbook, lines = the sheet's rows from line 1, one per line, as CSV lines in `read.delimiter`:
encoding guess and confidence, delimiter, header line, raw lines, counts, column list), `tags`,
`records` (paged by kind; filter by flag kind, slot, or text in any slot), `flags` (counts per kind
and slot), `anomalies`, `orphans`, `check` (counts per action and kind, new sets, types, fields,
flags by policy, blocking reasons, `itemsWithoutTitle`, `canRun`, `digest`). The review-at-scale sections are `shapes`,
`histogram`, `identical`, `unpaired`, `values`, `nameWords`, `columnMatches` and `listCandidates` (see "What the
admin screens need at scale"). A request may carry `seed` (it draws the sample records) and a
`plan` to preview without saving it.

## Command line

`romeka import run --plan plan.json --as <email> [--dry-run] [--confirm <count>]`, `romeka import
undo <id> [--preview] [--force all]`, `romeka import list [--page N] [--per-page N]`. They call the
same omeka-api functions as the routes. `run`, `undo` and `list` take `--json` (one document when the
command ends); Ctrl-C during run or undo is Stop, a second Ctrl-C exits. `romeka import csv` and
`romeka import media` were removed in P7; `romeka import template` (a resource template from JSON)
stays.

## Database (migration 0006, SQLite and MySQL; claimed 2026-10-20, romeka-s-d5 agreed)

No install holds an import worth keeping (8124: one draft that never ran, zero import resources,
measured 2026-10-20), so 0006 replaces the v1 import tables instead of converting them. It drops
`romeka_import_resource` and `romeka_import` and creates the v2 tables. MySQL gets the same
migration so a fresh MySQL install builds the v2 schema.

- `romeka_import (id, owner_id, sources TEXT, plan TEXT, ran_plan TEXT NULL, saved DATETIME NOT NULL, revision INTEGER NOT
  NULL DEFAULT 0, status, job_id, summary TEXT NULL, copied_from NULL, created, finished NULL)`,
  status CHECK over the v2 statuses, FKs as v1 (`ON DELETE SET NULL` for owner, job, copied_from).
  JSON members are LONGTEXT on MySQL.
- `romeka_import_resource (import_id, kind VARCHAR(32), target_id, record VARCHAR(512), change_kind
  VARCHAR(16) NOT NULL DEFAULT 'created', written DATETIME NOT NULL, PRIMARY KEY (import_id, kind,
  target_id))`, `ON DELETE CASCADE` from the import, an index on `(import_id, record)`.
- `romeka_import_before (import_id, kind VARCHAR(32), target_id, image, PRIMARY KEY (import_id,
  kind, target_id))`, `image` = JSON of values (with annotation values), template, class, owner, visibility, item sets,
  sites (with positions for item sets), media order and primary media, tagged with its kind.
- `romeka_import_upload (import_id, id VARCHAR(64), path, length BIGINT, received BIGINT, created)`
  (no `offset`: reserved in MySQL).
- `romeka_import_entry` (the evidence index): `(import_id, source VARCHAR(64), path, size,
  modified, media_type, flags)`, keyed by `(import_id, source, path_hash)` where `path_hash` is the
  SHA-256 of the path, computed in Rust (not a generated column), so MySQL's 3072-byte key limit
  never binds.
- On MySQL every key text column (`source`, `path`, `record`, upload `path`) is `utf8mb4_bin`, so
  `A.jpg` and `a.jpg` stay two keys. No column is named `offset` or `change` (reserved words).

The same unit deletes the v1 import code from `import2/base` (`crates/omeka-api/src/import/`, the
v1 routes in `crates/omeka-server/src/imports*`, `crates/omeka-cli/src/jobs/import_archive.rs`),
because it cannot compile against the new tables. The admin's v1 Import page stays until P4
replaces it; it has no routes in between. Main keeps v1 until v2 lands.

## Beyond upstream

Per-column separators; join normalisation and file-name joins; several sheets per import; folders,
staging uploads and URLs in one import; decisions that survive a new rule; flags with policies
instead of rejection; EDTF dates kept as written; undo of every action except delete; the touched
check; retry and copy; anomalies; protected files of private resources; ODS, TSV, UTF-16, Latin-1
and cp437 names (upstream reads UTF-8 only); one URL guard for every ingester.

## Scenarios (e2e and server tests)

Fixture folders are generated by scripts; no committed binary over 10 KB. Each row names its oracle.

| # | Evidence | Pass when |
| --- | --- | --- |
| S1 | the BHC_006 demo | 4 artifact items, 4 photo items, 1 scan item, all private; `_scratch` files flagged `not-media` or unmatched |
| S2 | Devanagari, Tamil and accented names, no sheet | one item per object; the example matches itself |
| S3 | flat folder, AF/PH code in the name, a register | template and set taken from the name part |
| S4 | `Box n/Folder m/0001.tif` | one item per folder pair; media in page order; first page primary |
| S5 | camera dump plus a sheet with a file-name column | rows join by file name |
| S6 | register with one row per image | media rows attach by item key |
| S7 | UTF-16 TSV, `\|`-split values, `Title_en` and `Title_hi` | values split, languages set |
| S8 | mixed sheet: item sets, items, media | three kinds created and linked, links by identifier |
| S9 | rerun of S1 with a fixed register, action `revise` | values change; undo restores them |
| S10 | undo after a cataloguer edits one item | that item kept and listed; the rest undone |
| S11 | upload a ZIP with a cp437 name, an escaping path and a bomb entry | name decoded; escaping entry refused; bomb refused |
| S12 | URL rows: public, loopback, redirect to loopback, DNS name to a private address | public ingested; the rest refused |
| S13 | delete action | `confirm` required; not undoable |
| S14 | private import, then fetch a file signed out, signed in, by API key | 403, 200, 200 |
| S15 | S1, decisions made, then a new pattern | decisions on surviving files still apply; others listed as orphans |
| S16 | re-sorted register with value-keyed and line-keyed decisions | value-keyed kept; line-keyed orphaned |
| S17 | kill the job mid-run, then retry | the import ends `done` with no duplicate |
| S18 | CR-only CSV, duplicate headers, an unclosed quote | rows read; both columns mappable; the bad row flagged |
| S19 | symlinked folder, dot files, Latin-1 names | counted as anomalies; names decoded and flagged |
| S20 | two admins save one draft | the second save answers 409 `stale` |

## Units

Owner paths are enforced by review: a diff outside its unit's paths is sent back.

v2 server code was built in a new module, `import2` (`crates/omeka-api/src/import2/` while units were in flight); P3-db deletes the v1 module on `import2/base`, and the unit I-rename renamed it to `import` (`crates/omeka-api/src/import/`) once every unit had landed (a rename earlier would conflict with every unit in flight). In the table, `import2/…` means that module. Main keeps v1 and receives v2 only when P4, P5 and P6 pass together.

| Unit | Owner paths | Depends on |
| --- | --- | --- |
| P0-compiler, P0-jobs, P0-media, P0-starters, P0-docs | their briefs | |
| P2-store | `crates/omeka-media/src/store*`, every `FileStore` call site | P0 landed |
| P2-files | `crates/omeka-server/src/files_allow*`, `deploy/Caddyfile`, the `/files` headers | P2-store |
| P2-urlguard | `crates/omeka-media/src/http*`, every ingester's fetch | P2-store |
| P3-db | `crates/omeka-db/**` (migration 0006, repos), deleting v1 import code in api, server and cli | |
| P3-plan | `import2/{plan,values,decisions}*` | |
| P3-evidence | `import2/{archive,evidence,sheet}*`, `crates/omeka-server/src/config*` roots | P3-plan, P3-db |
| P3-derive | `import2/{derive,grouping,join,slots,matching,flags}*` | P3-evidence |
| P3-wire | `crates/omeka-server/src/imports*`, `import2/{preview,check}*`, the cutover | P3-derive |
| P3-run | `import2/{run,ledger}*`, `crates/omeka-cli/src/jobs/import*` | P3-derive, P3-db, P2-store |
| P5-undo | `import2/undo*`, `modified` fixes in write paths | P3-run |
| P5-actions | `import2/actions*` | P5-undo |
| P4-api | `web/admin/src/api/import*` | P3-wire |
| P4-evidence | `web/admin/src/pages/import/{home,draft,folder,files,example*}*` | P4-api |
| P4-slots | `web/admin/src/pages/import/{sets,types}*` | P4-api |
| P4-sources | `web/admin/src/pages/import/sources*` | P4-api |
| P4-grid | `web/admin/src/pages/import/grid*` | P4-api |
| P4-check-run | `web/admin/src/pages/import/{check,run,undo,history}*`, `web/admin/src/pages/jobs/**` | P4-api, P5-undo |
| P6-upload | `crates/omeka-server/src/uploads*`, `import2/staging*`, `crates/omeka-cli/src/jobs/{unzip,sweep}*`, `web/admin/src/pages/import/upload*` | P2-store, P3-wire |
| P7-cli | `crates/omeka-cli/src/commands/import*` | P5-actions |
| P8-readers | ODS reader, IPTC and XMP tags, more thumbnail formats | P3-evidence |
| P9-s3 | `crates/omeka-media/src/store_s3*`, signed URLs | P2-files |
| P10-sql | workspace: raw SQL into omeka-db, `Backend` through api, server and cli, MySQL backup and search, `serve --database-url`, MySQL e2e | P7-cli |
| I-locales | `web/admin/src/i18n/**` | each P4 unit |
| I-e2e | `web/admin/e2e/**`, fixture scripts | P4, P5, P6 |
| I-close | `docs/import-v1-assumptions.md` "Closed by", `docs/compat.md` | all |

## Decisions (log)

| Date | Decision | Why |
| --- | --- | --- |
| 2026-10-20 | Redesign: rules propose, decisions correct; flags not gates | affordance read; user |
| 2026-10-20 | Upstream parity plus extras; one importer; mixed rows | user |
| 2026-10-20 | Undo any import, touched resources kept; before-images for all but delete | user |
| 2026-10-20 | Private by default; files of private resources protected | user |
| 2026-10-20 | Store trait, then importer, then MySQL runtime (in scope) | user |
| 2026-10-20 | Decisions key on entries (files by source and path; rows by key value, else line) | identifiers change with the rule; line keys break on a re-sort |
| 2026-10-20 | Group key and identifier are different things; the join uses the group key | the identifier slot is resolved after the join |
| 2026-10-20 | Action per import; match key and scope per record kind | upstream parity; a per-row delete is too easy to make by accident |
| 2026-10-20 | `replace` never removes media | keeps every non-delete action undoable from before-images |
| 2026-10-20 | Separate `run_failed` and `undo_failed`; frozen `ran_plan`; digest check at run | retry, undo and drift each need an unambiguous state |
| 2026-10-20 | Evidence index cached per import | previews on large roots; the digest needs a fixed input |
| 2026-10-20 | Several archive roots by name | cheap once roots are named; v1 root keeps the name `archive` |
| 2026-10-20 | tus 1.0 core for uploads | standard, resumable, small client |
| 2026-10-20 | One URL guard for every ingester fetch, import and API | the url ingester has no guard today; hosted installs |
| 2026-10-20 | No `fix` policy: `keep`, `repair`, `leave`; four blocking plan kinds | the user's "flags, never gates"; blocking only where data would break |
| 2026-10-20 | One destructive migration, no v1 conversion; v1 import code deleted on the branch | no install holds imports (measured); user: no users to migrate |
| 2026-10-20 | Keep upstream's default file-validation lists (they refuse `.nef`, `.heic`, `.flac`, `.svg`, `.json`, `.mkv`, `.gz`); `not-media` on Check names the refused type and links to Settings > Security | parity; the operator widens the list, the import says how |
| 2026-10-20 | Slot value maps (also turn a set off); stop route; retry of a `done` import with failures | gaps found by the P4 prototype |
| 2026-10-20 | MySQL 0003 edited to drop a CHECK that MySQL 8.0 refuses (error 3823); no MySQL install exists yet, so the checksum change breaks nothing | the MySQL 8.0 suite had been skipping every test since 0003 |
| 2026-10-20 | Admin UX: a guided first pass (Your files, What we found, Your list, Where they go, Check, Add) that lands in seven tabs renamed Files, List, Item sets, Item types, All items, Check, Add; the word "item" with a gloss; the server card hidden when no root is set up for the user; plain words enforced by proto2/GLOSSARY.md and glossary-check.js | user (prototype round 2) |
| 2026-10-20 | Contract additions: `.xlsx`/`.xls` sheets (P8); a `pair` decision (row ↔ file by hand); likely copies by content hash for files of equal size (an anomaly) | user (prototype round 2) |
| 2026-10-20 | The UX works on shapes and causes, not single items, at 50 to 40,000 items | user: "the ux breaks as soon as you have more than 50 items" |
| 2026-10-20 | Round-4 calls: one marked example covers every part of a name (one click on the word that changes); downloaded lists show `Label [term]` headers; item type values that map to nothing get no item type and one Check question; pairing by hand one at a time up to 30 unpaired rows, above that a pairs list round trip; "worth a look" stays (under 2% or 7+ files) | user: "do as recommended on the 5" |
| 2026-10-20 | Prototype round 4 (facts only, round trip, Simple/Advanced): first pass 38-47 decisions, flat from 800 to 40,000 items, every screen under 22 ms; anomaly answers, name words and column matches added | round-4 report |
| 2026-10-20 | Facts only, never inferred meaning; list round trip (template.csv down, filled sheet up); Simple and Advanced modes | user: "shapes is making promises that only an llm can solve" |
| 2026-10-20 | UX at scale: shapes and causes, paged lists, changes to many that name their records; server additions listed under "What the admin screens need at scale" | user; round-3 prototype measured flat 20/21 decisions from 50 to 40,000 items |
| 2026-10-20 | Contract review: Sonnet adversarial pass found the identity cycle, line anchors, shared `failed`, undefined actions and security gaps; all folded in | second opinion |

## Run log

| Unit | Verdict | Evidence |
| --- | --- | --- |
| P0-docs | verified (claims checked against code) | import2/p0-docs |
| P0-media | unit-test-verified | 40 sniffed formats against libmagic 5.46 on the oracle; 422 bodies match upstream; 1115 tests |
| P4-integrate | verified (units.tsv); no test count recorded | `a0c9f5a` merges the four P4 branches into one: the v2 admin as one piece, with the e2e import spec driving v2 against the real port (`2e887dd`, `3f3cd6f`). A new draft groups by the name alone (`5a3d7c4`); files from this computer on both files screens (`f14ac43`); one marked example for both modes (`5cef27c`); one Add screen (`873322a`); the undo preview takes its key in the query string (`8de7087`) |
| I-locales | merged on import2/base (`bc62e99`); not in `units.tsv` | `ce7a175` the server messages and `f91816b` the import screens in the seven Indic locales, machine-translated and read; the order of "X of Y", the placeholders and the mode names corrected by hand |
| P10a-sql | verified (units.tsv); no test count recorded | `ae488b8`: omeka-db is again the only crate that holds SQL; MySQL answers for health, concatenation and fulltext; a snapshot is refused on MySQL. `serve` and the CLI still open SQLite only; the generic instantiation is P10b |
| P4-run | verified (units.tsv); no test count recorded | `bfa61ad`: the run and undo screens: start with the checked counts, progress, stop, the end with failures and retry, undo with the kept list |
| P4-advanced | verified (units.tsv); no test count recorded | `031f8c3`: Advanced mode: files and the pattern editor, lists, fields, problems, existing items, changes |
| P4-simple | verified (units.tsv); no test count recorded | `a49fd3f`: Simple mode: your files, what we found, one example, your list, where they go, check, add |
| P4-lists | verified (units.tsv); no test count recorded | `4981f00`, `ffffe36`: the review lists (every item, every file, pair by hand, groups by facts, the files chart, identical files, the list round trip, change many), the pairs list round trip, the entries filters `kind` and `sheet`, the reasons `identical` and `noRow`, Indic locales filled and read |
| P9-s3 | landed on main | `0920077`, `baa22db`: an S3-compatible object store behind the Store trait, signed URLs for originals and private files, compose passes the store settings. Open items are in `followups.md` (private thumbnails share public prefixes, backup is local only) |
| P8-finish | verified (units.tsv); no test count recorded | `9e794c4`: IPTC and XMP tags reach slots value by value with the 1252 flag; large thumbnails in a run; workbook previews and sheet names; tag labels |
| P6-upload | verified (units.tsv); no test count recorded | `b5083e7`, `ec917e1`: resumable uploads into staging (tus 1.0 core), safe ZIP unpacking, limits, the sweep with an hourly tick, URL bodies streamed, the upload component |
| P4-shell | verified (units.tsv); no test count recorded | `c750e8c`, `b259807`: the import frame (home, past imports, Simple and Advanced shell, a plan store that saves as you go); v1 import pages removed; the `partly_undone` status |
| P7-cli | verified (units.tsv); no test count recorded | `105fa70`: `romeka import run`, `undo` and `list` drive the one importer; `import csv` and `import media` are removed |
| P8-readers | verified (units.tsv); no test count recorded | `15f0056`: workbook registers (xlsx, xls, ods), IPTC and XMP tags, 1252 text, GPS to six places, bounded thumbnails for large TIFF and JPEG, JP2 |
| P4-api | landed on import2/base (merges `069de08`, `ab754b7`); `units.tsv` still says running | `64cc933`, `c445cad`: the typed client for the v2 wire, with fixtures written by the real routes |
| P5-actions | unit-test-verified | 2,206 workspace tests x3; 403 MySQL tests each engine; S13, S9 update/replace + exact undo, undo B then A, undo preview equals undo; 11 mutations |
| P3-extras | unit-test-verified | 2,155 workspace tests; 9 mutations; 40k preview with every section 545-595 ms quiet, over 600 ms under load 14-17 |
| P5-undo | unit-test-verified | 2,110 workspace tests; 393 MySQL tests each on 8.0 and MariaDB 11; S9b, S10, later import, stopped run, interrupted undo; 5 write paths fixed to move modified |
| P3-facts | unit-test-verified | 2,135 workspace tests; S1 with groups; list round trip with a Devanagari title through the routes and a run; 40k preview with every section 534-548 ms; formula guard round-trips exactly |
| P3-decide | unit-test-verified | 2,084 workspace tests; 9 mutations; streamed digest saves ~20 ms at 40k |
| P3-run | unit-test-verified | 2,086 workspace tests; S1, S4, S6, S8, S9a, S17, 66 MB streamed (+3.6 MB RSS), loopback URL refused; 7 mutations caught |
| P3-fixes | unit-test-verified | 2,007 workspace tests; 391 MySQL tests each on 8.0 and MariaDB 11; 9 messages rewritten, 0 glossary hits |
| P3-wire | unit-test-verified | 1,953 workspace tests; S1 and S20 through the routes; digest and label mutations caught; preview 10k ~100 ms, 40k ~575 ms on a loaded machine |
| P3-writes | unit-test-verified | 319 SQLite, 379 each on MySQL 8.0.46 and MariaDB 11.8.9; 24-case apply/restore property test; 5 mutations caught |
| P3-derive | unit-test-verified | 149 import2 tests, 16 mutations (2 survivors fixed), 10k 95-116 ms, 40k 444-528 ms on a loaded machine |
| P3-db | unit-test-verified | 1,782 workspace tests; 346 MySQL tests each on mysql 8.0 and MariaDB 11; start race 20/20; guards removed fail their tests |
| P3-evidence | unit-test-verified | 79 import2 tests, 917 api+server tests, 5 mutations caught, 100k walk median 387 ms warm |
| P3-plan | unit-test-verified | 38 import2 tests, 378 omeka-api tests, clippy clean |
| P0-compiler | unit-test-verified | 24/24 example tests, 711 admin tests, rg check of compiled patterns, perf 85,387 B |
