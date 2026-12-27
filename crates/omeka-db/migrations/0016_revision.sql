-- omeka-db 0016_revision (SQLite): how many times each record was saved, so a save can say which
-- state it replaces. Upstream has no such table, and its own tables stay as they are: an earlier
-- release and Omeka S itself go on reading and writing them.
--
-- - `kind` is `resource` (items, item sets and media share their ids), `site`,
--   `resource_template` or `custom_vocab`. A page counts in `romeka_site_page_version`;
-- - no row is revision 0. The first save of a record makes the row;
-- - `user_id` and `saved` say who made the last counted save, and when.
--
-- The row of a deleted record stays: ids are never used again (`AUTOINCREMENT`), and an undo of the
-- delete brings the record back with its id and goes on counting.

CREATE TABLE romeka_revision (
    kind TEXT NOT NULL CHECK (kind IN ('resource', 'site', 'resource_template', 'custom_vocab')),
    target_id INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    user_id INTEGER,
    saved TEXT NOT NULL,
    PRIMARY KEY (kind, target_id),
    FOREIGN KEY (user_id) REFERENCES user (id) ON DELETE SET NULL
) WITHOUT ROWID;

CREATE INDEX romeka_revision_user ON romeka_revision (user_id);
