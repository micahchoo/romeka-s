-- omeka-db 0016_revision (MySQL): how many times each record was saved; see the SQLite migration of
-- the same number for what each column holds.

CREATE TABLE IF NOT EXISTS romeka_revision (
  kind VARCHAR(32) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL,
  target_id INT NOT NULL,
  revision BIGINT NOT NULL,
  user_id INT DEFAULT NULL,
  saved DATETIME NOT NULL,
  PRIMARY KEY (kind, target_id),
  INDEX IDX_ROMEKA_REVISION_USER (user_id),
  CONSTRAINT FK_ROMEKA_REVISION_USER FOREIGN KEY (user_id) REFERENCES `user` (id) ON DELETE SET NULL
) DEFAULT CHARACTER SET utf8mb4 COLLATE `utf8mb4_unicode_ci` ENGINE = InnoDB;
