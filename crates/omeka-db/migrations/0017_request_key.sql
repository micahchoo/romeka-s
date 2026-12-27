-- omeka-db 0017_request_key (SQLite): the keys that creates came with, so that a create sent twice
-- makes one record. Upstream has no such table.
--
-- - `request_key` is chosen by the client, and belongs to its user;
-- - `body_hash` is the SHA-256 of what was sent, so that a key with another body is seen;
-- - `target_id` is the item, item set or media that was made. It is no foreign key: when the record
--   is deleted, the key must still say that it was made.
--
-- The hourly sweep removes a key after a day.

CREATE TABLE romeka_request_key (
    user_id INTEGER NOT NULL,
    request_key TEXT NOT NULL,
    body_hash TEXT NOT NULL,
    target_id INTEGER NOT NULL,
    created TEXT NOT NULL,
    PRIMARY KEY (user_id, request_key),
    FOREIGN KEY (user_id) REFERENCES user (id) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE INDEX romeka_request_key_created ON romeka_request_key (created);
