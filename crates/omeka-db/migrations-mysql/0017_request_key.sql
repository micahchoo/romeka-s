-- omeka-db 0017_request_key (MySQL): the keys that creates came with; see the SQLite migration of the
-- same number for what each column holds.

CREATE TABLE IF NOT EXISTS romeka_request_key (
  user_id INT NOT NULL,
  request_key VARCHAR(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL,
  body_hash CHAR(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL,
  target_id INT NOT NULL,
  created DATETIME NOT NULL,
  PRIMARY KEY (user_id, request_key),
  INDEX IDX_ROMEKA_REQUEST_KEY_CREATED (created),
  CONSTRAINT FK_ROMEKA_REQUEST_KEY_USER FOREIGN KEY (user_id) REFERENCES `user` (id) ON DELETE CASCADE
) DEFAULT CHARACTER SET utf8mb4 COLLATE `utf8mb4_unicode_ci` ENGINE = InnoDB;
