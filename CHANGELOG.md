# Changelog

Notable changes to Romeka S. This history starts at the import commit: everything before it is the
Omeka S port this fork was taken from, and it is not replayed here.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project follows
semantic versioning.

## [Unreleased]

### Added

- The Items field filter can match one exact text (`field=<id>:is:<text>`), besides empty and filled.
- The admin shell (`index.html`) is sent with `Cache-Control: no-cache`, so a browser open across a deploy loads the new
  admin at its next load instead of a cached shell that names the old files.
- The admin's own script and style files, whose names carry a hash of their content, are sent with a cache time of one
  year, so a second visit after a deploy asks the server for none of them again. A deployment with its own copy of
  `deploy/Caddyfile` takes the new file and restarts the container.
- The API takes media files in the fields `file[0]`, `file[1]` and so on, as Omeka S documents, and several files in one
  request. The field `file` still works. When one media of a new item is refused, the files already stored for its other
  media are removed.
- The dashboard tells administrators when the last backup failed or is over 8 days old, when stored files are missing,
  and when a job failed. The System page shows all three, and `romeka check` prints them. An archive that is saved
  another way says so once on the System page.
- Site check names page blocks whose items were deleted.
- The end of an import says when public items are on no site.
- A new table, `romeka_revision`, counts the saves of a record. No table of Omeka S changes.
- The API gives a signed-in client the revision of an item, an item set, a media, a site, a page, an item type or a term
  list (`romeka_revision`). A client that sends it back as `romeka_replaces` gets 409 when the record has changed since.
  A client that sends nothing works as before.
- Release note: while an older version or Omeka S writes to the same database, its changes to item types and term lists
  are not counted.
- When somebody else saved a record after you opened it, the admin says who and when, and asks before it saves yours
  over it.
- `POST` of an item, an item set or a media takes an `Idempotency-Key`. The same request sent again within a day answers
  the first record. The keys are in a new table, `romeka_request_key`. The admin sends one for each form.

### Changed

- A full update (`PUT`) of a vocabulary must say its properties and classes; a request that leaves them out is refused
  with 422. An empty list removes them all, and `PATCH` keeps them. Each entry of these lists must name a member of the
  vocabulary by its `o:id` or describe a new member.
- In an API write, each entry in the lists of a site (pages, item sets, users), of a page (blocks and their attachments),
  of an item type (fields) and of a property (values) must be an object, and an item's sets and sites must be objects or
  ids. A site update must name pages of that site. An entry in the item sets or users of a site, or in the fields of an
  item type that is updated, must name its record. Another entry is refused with 422.
- Lists of items on a public site open faster, most of all when the items hold many files or when the database is on
  another machine. The pages do not change.
- Search results and page blocks on a public site open faster when their items hold many files. The pages do not change.
- A very long list of items or media from the REST API needs much less memory. The answer is the same.
- `GET /api/site_pages` reads the blocks of all listed pages together: 10 questions to the database instead of 74 for 14
  pages. The list comes much sooner when the database is on another machine. The answers do not change.
- A page with many pictures on a public site asks the database far fewer questions: 32 instead of 78 for 8 pictures. The
  server answers more pages a second when many people visit at once, and a page opens much sooner when the database is on
  another machine. The pages do not change.
- A save and a preview of a site page ask for all its pictures together, not for each alone. Both answer much sooner for a
  page with many pictures when the database is on another machine. What is stored and shown does not change.
- An import that lists more than 50 failed records stores that list once a second and at the end, not after each record.
- The undo of an import stores a report that lists more than 50 records once a second and at the end, not after each
  record.
- The preview of an import's undo, and the undo, no longer read the whole item list of the import again for each file.
  For an import of 1,700 items with 4,900 files the preview takes under 1 s.
- Import, Structure step: a list where many rows and many files do not match is read much faster. For 2,000 files the
  proposal takes 0.14 s instead of 4.4 s. The proposals are the same.
- With files in an S3 store, emptying the trash works on 8 files at once, no longer holds up other pages, and goes on when
  the request ends. After 10 seconds `POST /api/romeka/bulk/trash/purge` answers 202 with `{"stillEmptying": true}`, and
  the admin says that it goes on by itself. A bulk delete and its undo move the files of a record at the same time.
- A search takes at most 40 property conditions. A request with more answers 400 with a message that says so: `/api/items`,
  `/api/item_sets`, `/api/media`, the items CSV, and a site's browse pages. Rows with no type or no text do not count.
  A query stored in a page block or an item pool runs whatever its length.
- `POST /api/romeka/bulk` answers 422 and names the filter when a filter in `query` gives it nothing to narrow by: an
  unknown name, an empty list or text, `null`, a value that is no id, an incomplete `property` row. Before, that filter
  dropped out and the change could take every item. A query with no filter still means every item.
- `GET /api/items` with an empty `page` and a `limit` of 0 or less answers an empty list with the real total in every
  order, as descending order did.
- The last use of an API key is stored at most once a minute, and the time of a session at most once in five minutes.
  A session can so end up to five minutes before its 14 idle days are over.
- `/health` and `/ready` are logged at `debug` when they answer 2xx, so the default log no longer shows them.
  `ROMEKA_LOG=debug` does. A 503 from `/ready` is logged as an error.
- The question the proxy asks before each stored file (`GET /api/romeka/files/allow`) is logged at `debug` when the
  answer is yes. A refusal and an unknown file stay at `info`.
- A check of the stored files writes the lines of its log together, at most every five seconds. On a site where many
  files are missing or have no recorded SHA-256 it ends sooner and writes much less to the disk.
  The files that an unpacked ZIP leaves out or renames are also written to the log together.
- The office worker looks each minute for a file the server could not convert, so a Word file or a 16-bit TIFF has its
  copy about a minute after the upload, not up to an hour. `ROMEKA_OFFICE_INTERVAL_SECS` keeps its meaning: the time
  between two full passes, which also retry failed copies. A Portainer stack takes the new `command` of the service.
- With files in an S3 store, a pass of `romeka media derivatives`, and so of the office worker, asks for the thumbnails of
  imported pictures by the list, 1,000 names a request, and no longer three times a picture.
- `romeka media derivatives` prints the media it worked on and those with a row that waits or failed, then the totals,
  not every media. `--media ID` always prints the rows of that media. A pass with nothing to do no longer reads
  the originals: 1.4 MB instead of 1 GB on a collection of 996 media.
- `romeka media sweep` keeps the files of records in the trash, so an undo finds them, and, while an import runs, the
  files stored since it started. The summary line counts the files it skipped.
- Tiles made for the zoom viewer are now removed with their picture, and are no longer part of a backup, because the server
  makes them again. `romeka media sweep` lists tile folders whose picture is gone: run it once after the upgrade. Backups
  made before this version are not changed.
- The captions kept for the undo of a replace are now removed with their media. The trash keeps them, because a record can
  come back from it. `romeka media sweep` lists those whose media is gone.
- The zoom viewer shows a camera file or a special TIFF at full size once its full-size copy is ready, also when somebody
  looked at it before.
- The media page shows a new preview when it is ready, with no reload.
- Lists and pages read only what they show. The gain grows with the archive: with 20,000 items on SQLite, a
  site's item list now takes about 15 ms. This covers the site's lists, search results and page blocks, the
  Items and Media pages, the page of an item that many records link to, IIIF manifests and collections, and
  the counts on the Item types, Classes, item picker and file check screens.
- The dashboard's "Files last checked" and the Jobs list no longer read the stored result and log of every past job. With
  a year of weekly file checks in an archive of 47,000 files, the dashboard answers in 31 ms instead of 109 ms. One old
  job with unreadable arguments no longer fails every page of the list.
- SQLite connections no longer wait for each other while they read, so pages are faster when several people read at the
  same time. If you build the binary yourself, run `cargo` inside the repository (README, "Run it on your machine").
- Searches are faster. With 20,000 items, most searches on one property now take less than 0.1 seconds on SQLite, and
  ten conditions about 0.5 seconds on MySQL. A full-text search reads only the rows it found.
- Writes are faster on a large SQLite archive, and other people can save while they run. With 17,000 items, an import of
  1,000 items went from 25 seconds to 3, and a bulk edit of 2,000 items from 114 to 11. The preview of an import, the
  import or delete of an item with many files, and a merge of tags are faster too.
- The CSV download of items and `romeka export csv` need about half the memory (371 MB instead of 778 MB for
  17,000 items) and less than half the time. The file is the same.
- Thumbnails are made faster: an import of 30 photos of 12 megapixels went from 5.1 seconds to 2.0. New thumbnails keep
  their size and look, but their bytes differ. Existing thumbnails stay as they are.
- The admin shows each screen up to 0.3 seconds sooner on its first visit, and the first preview of a site's Theme page too.
- The first opening of a panel, such as the delete question, an item's history or the bulk change panel, is also up to 0.3
  seconds sooner.
- "Save and next", and an address that opens an item to edit, show the form sooner on a slow connection: they ask for its
  lists together with the item, not after it. A plain read of an item asks for nothing new.
- The screens of a site and the card of an item set open one round trip sooner over a slow connection: parts of a screen
  that ask the server for the same thing at the same moment now share one request.
- The title and the logo of a public site link to the page the site opens on, so a click on them needs one request, not two.
  The address of the site itself still leads to the same page.
- A page opens from its site's hub one round trip sooner over a slow connection: the page is read once, not twice.
- The bulk change panel says that a small change is over as soon as it is, and no longer about 2 seconds later. Stop shows sooner too.
- For theme and block code in Rust: `View::Item`, `View::ItemSet` and `View::Media` carry a `ShownResource`, and a page
  block's `ResourceView` no longer has `media_embeds`, `site_pages`, `linked_resources`, `share` or `iiif_manifest`.
- A field has one name on every admin screen outside Standards: the item type's own name for it, else
  its plain name ("Place", "Reference number"), else its vocabulary label. The item record, the item
  form, History, Linked from, the Items filters, the bulk preview and the site editor's field pickers
  used the vocabulary label ("Spatial Coverage", "Identifier") while the Fields page and item types used
  the plain name. A lint rule now refuses a page that reads a field's vocabulary label itself. Only the
  displayed name changed: property labels and item type field names are stored as before.
- The item form names value kinds as item types do: "Web address" for URI and "Link to a record" for
  Resource, with "Record number" for the linked record's id.
- A record with no title is "[Untitled] #12" wherever a number tells it apart; the bulk preview, bulk
  delete and History each worded it differently.
- `romeka restore` moves the checked files into the store. Before, it copied them, so a restore into an empty place needed
  room for the files twice. Where the store is on another file system it still copies. An interrupted restore leaves no
  partly written file when files can be moved, and a write-protected old file no longer stops it half way.
- `romeka restore` waits until the disk holds what it wrote, before it replaces anything and before it says `restored`. It
  names the folder that a killed restore left beside the store. `romeka backup` and `deploy/backup.sh` also wait for the
  name of the archive.
- `romeka backup` can run while people add and delete records. `romeka restore` warns about a file the archive lacks and
  exits 0, and exits 3 when it refused the archive and changed nothing.
- The history of an item states the note of a value after it.
- A save of an item with many files asks the database far fewer questions: 36 instead of 335 for 300 files. What a search
  finds does not change.
- Adding or removing many items on a site reads only which sites the items are on, so other saves wait less. On MySQL and
  MariaDB the change no longer fails because of a save at the same moment, and the item history shows that save.
- A gallery, a timeline and a map read their items and pictures together, not each alone. A page with one saves, previews
  and opens sooner, most of all when the database is on another machine. What is stored and shown does not change.
- Import, Structure step: an archive of about 10,000 files or more gets each answer sooner. What the step offers does not
  change.
- `romeka export jsonld`, `romeka export csv` and the CSV download of items read their records in groups and need much less
  memory. The files are the same. `romeka export jsonld` writes its output only when every record is read, so an export
  that fails while it reads leaves the last one as it was.
- A list that names up to 1,000 media or items by id reads those records only, also in the order of a title and as CSV. On
  a large archive the pictures on the cards of the page editor and Site check come sooner. The answers do not change.
- With files on a disk, the tools that make previews and playable copies open the stored original and no longer a
  temporary copy of it, so the preview of a long film needs no temporary space. With an S3 store nothing changes.
- The admin reads fields whose names use any script, as the server does.
- The public page of an item reads its files together and measures the first one, not each alone. The first visit to an item
  with many new recordings, and the page of an item with many photos, open sooner. Which files a visitor may see does not
  change.
- The IIIF manifest of an item and the search inside it measure up to 8 files side by side, in the same order. The first
  manifest of an item with many recordings, or with files in an S3 store, comes sooner. The answers do not change.
- A field of the archive's own (`local:`) is found by its label, and each label has a field of its own, in the item form,
  the item type form and an import. A new field gets an ASCII name, which Omeka S can read: `local:shelfMark`, or
  `local:field2` for a label in another script. The label stays as typed. `POST /api/romeka/fields` with an `o:label`
  finds or makes such a field.
- The page date block of a public page prints its dates in the installation's time zone, as Omeka S does.
- The admin shows a control only when the server allows it for that role.
- A slug made from the title of a site or a page drops accents: "Édition née" gives `edition-nee`. Stored slugs do not
  change.
- A page that is open during an upgrade goes on to work for a week: the image keeps the admin files of the image it
  replaced in the `romeka-caddy` volume, about 6 MB each. This starts with the upgrade after the one to this version. A
  deployment with its own copy of `deploy/Caddyfile` takes the new file and restarts the container.
- A part of a page that does not load says so in its place, with "Try again", and what you typed stays.
- A request that fails on the server is logged as an error with its reason. What the reason has in quotes is left out.
- Warnings of background jobs are in the server's log.
- `romeka serve` does not start when the file store has none of the stored files. `--without-files` starts it anyway, and
  so does `ROMEKA_WITHOUT_FILES=1` in the container.
- A file whose preview an import could not make shows the reason, as an uploaded file does.
- The forgotten-password page says when an installation sends no mail. `POST /api/password/forgot` then answers 200
  `{"mail": false}` for every address, and 204 as before when there is a mail relay.
- The container restarts a server that stops answering, and its logs have a size limit. The limit is in the compose and
  stack files: a deployment with its own copy takes the `logging` lines.
- A delete of an item or a media stores its result in one step. When the file store keeps a file, the delete succeeds and
  the log says so.
- The migration of an Omeka S database waits for the disk before it reports: first for the copied files, then for the
  database.
- `POST /api/items` with files stores the item and its files together, and is not cut off by the request time limit for up
  to an hour. `POST /api/media` does the same for its file.
- The check before an import lists as new only the fields that the run makes. A field that the archive has already is not
  listed, also when the header spells it with other capitals or spaces.
- An import says `done` after it has decided which of its films need a playable copy. Stop works in that time too.
- The menu of a public site leaves out a link that leads nowhere for the visitor, such as one to a private or deleted page.
  The links below it take its place, and the menu editor still shows it.
- The job of a bulk change that is running cannot be deleted, as for an import: the answer is 409. Stop ends the run.
- A set-password link works for two weeks. A later use is refused and leaves the account as it is. `romeka user
  grant-admin` also activates the account, and the operator guide says how to get back in when no administrator can sign in.
- When a record is deleted for good, the notes on the links to it go too. The trash keeps them for an undo.
- A link to a record must name a record of the kind that its data type admits, as in Omeka S: `resource:item` an item,
  `resource:itemset` an item set, `resource:media` a media. Another record is refused with 422.
- The hourly cleaning of unfinished uploads also removes the files of users who no longer exist.
- The question before an item set is deleted names the term lists that take their terms from it.
- The history of an item opens also when it holds a kind of change that a newer version stored. The entry says "Other change".

### Fixed

- The title of a record follows its item type: it changes when the record gets another type, and when the type or its
  title field changes. Each reader is shown the first title that they may see.
- A search finds a record by the title of a record that it links to, as that title is now.
- Rebuild the full-text index once after this update (operator guide, "Upgrade and roll back").
- The plain text stored for a timeline or map uses the public title of every item.
- The API answers a page block as the records that it shows are now, without a save of the page.
- The History list of a page shows every save. It missed one that came in the same second as the save before it.
- A media opened at the moment its pictures were stored could stay without its poster or first page until a reload. The
  API then said that the preview was ready and named no picture; now each answer says one or the other.
- A public page opened at the moment a new file's pictures were stored could show a video without its poster, while the API
  and the admin already showed it. Every page, list and API answer now shows a new picture from the same moment. A worker
  stopped by a power cut at that moment left the public pages without the picture for good; now the next worker ends its
  work.
- The heading and the breadcrumb over the page editor show a page's new title as soon as it is saved, not at the next visit.
- A message under the notes of a media ("Saved.", "Deleted.") stays for its two seconds, also when it follows another
  message.
- The frame of an embedded media uses the title that the reader may see, as the API does.
- The undo of a move to the trash puts back the links between the records it restores. When a link stays out, the run
  says why.
- The undo of a move to the trash writes the search entry of a record together with the record. On MySQL such an undo is
  about twice as fast.
- `romeka serve` says when the database and the program do not fit, and what to do. It stops when the database lacks a
  migration of its version. It serves a database that a newer version changed with a warning in the log, unless a
  migration says that older versions must not work with it.
- The bundled SQLite is now 3.51.3. It has the fix for a rare bug in the write-ahead log that SQLite describes at
  <https://www.sqlite.org/wal.html#walresetbug>. SQLite calls it very unlikely. Building from source now needs Rust 1.94.
- A title or a description inside a photo that has a stray "&" is read whole. Before, it was left out. The library that
  reads this text is newer and has the fixes of published security notices.
- Newer versions of the libraries that clean HTML, send mail, read spreadsheets and read JSON and addresses. They have the
  fixes of published security notices.
- The lock of a background worker is free as soon as the worker lets it go. A program started at the same moment could hold
  it a little longer, and then the row of a dead job stayed "in progress" until the next look.
- The undo of an import keeps an item it added whole: when somebody worked on one file, linked to it or shows it on a
  page, the other files of the item stay too. An item and its files go in one step, or none of them, and the preview says
  the same.
- A restore that was cut short is remembered until one ends: every command except `romeka restore` refuses the database
  until then, and says how to go on. `deploy/restore.sh` also stops the office worker while it restores.
- Files that an import adds to an item come after the files the item already has, also when some of those were deleted
  before. Adding 2,000 files to one item takes 3 s instead of 14 s.
- The undo of an import keeps an item or a file that a page of a site shows, and says so in its preview and report.
- When item sets are added to a site, removed or moved, their new date is stored in the same step, so the undo of an import
  does not take such a set for untouched.
- The undo of an import keeps an item, file, set, type or field that somebody changes or starts to use while the undo
  runs, and the item of a file that somebody edited, linked to or wrote a note on.
- A first start of the container that was cut short is finished by the next one.
- A disk that is full while `romeka restore` copies the database is now a refusal: exit code 3, nothing changed and nothing
  left. `deploy/restore.sh` removes its copy of the archive from the database volume also when it stops early.
- On MySQL and MariaDB, turning words into a list and deleting an item set no longer fail because of a save at the same
  moment, and the item history shows that save. On MySQL the undo of a deleted set also brings back an item that joined
  the set at that moment.
- A bulk run whose work was closed no longer moves records, and a run says that it is alive while it moves files, so a
  slow store no longer ends it early.
- "Put this value back" and Undo restore a value with its type and notes. The undo of a bulk change or an import leaves
  the values the change did not touch as they are. An undo or a history entry stored by an earlier version does not hold
  the owner and the class of a removed note: that note comes back private and with no owner.
- Bulk changes and batch jobs follow the same value rules as the item form: a change acts on the values the person it
  acts for reads, and the preview of a bulk change lists and counts those. The other values stay as stored, in their place.
- `Omeka\Job\BatchUpdate` removes the note of a value it removes. The note stayed in the database.
- An update keeps the data type, the link address and the note details of values that did not change, also when the
  body holds the values in a new order or without some of them.
- Uploads on a slow line arrive. A file, a picture for Assets or an import list that needed longer than
  `ROMEKA_REQUEST_TIMEOUT_SECS` (30 seconds) stopped with "Request Timeout". Now the time starts again while a signed-in
  person's file keeps arriving. A line that goes silent still ends after that time. When the server stops, open requests
  get one request timeout to finish, so a long upload does not delay the stop.
- A value whose data type comes from a module Romeka S does not have, and which holds a link address, reads as `uri` with
  its address, as in Omeka S. It read as text without the address.
- An item, item set or media read from the API can be changed and sent back with `PUT` or `PATCH`. The API refused members
  it had written itself, such as the thumbnail addresses. A misspelt term is still refused.
- A file sent to the API with a semicolon in its name keeps the whole name: `one;two.txt` was stored as `one`.
- When the connection to a MySQL or MariaDB server breaks while an import stores a record, unpacks a ZIP or takes a
  list, the stored files stay, because the database may name them already.
- `Omeka\Job\IndexFulltextSearch` dropped the site pages, the text of html media and the values of
  annotations from the search index. It now writes the rows a save writes.
- On an update of an item, item set or media, the stored record is read in one step, so a note cannot be left out when
  several people save the same record. The last save still wins for what its author sent.
- On MySQL and MariaDB, a bulk change, a bulk delete, an import and their undos no longer stop, or
  leave a record out, when somebody saves one of the same records at that moment. A bulk delete and the undo of a bulk
  change or delete also see what that save wrote.
- A save, an import, a bulk change, a delete and an undo remove a note only when the stored row is a note, and only of the
  record they change. Marking the thumbnails of a media changes only that mark.
- Creating a media or an item set stores its row and its values together. When the values cannot be stored, no record
  without values is left, and the files stored for the new media are removed.
- Search stays complete while its index is built again (`Omeka\Job\IndexFulltextSearch`), also when that job stops part
  way.
- A search with an `or` row keeps its other filters: "in this set, and subject is red or blue" finds only records of the
  set, as upstream does. Such a search can now find fewer records, in lists, bulk changes and site item pools.
  A pool applied before may have put other items on its site: apply it again with "Replace with these".
- The advanced search of a public site finds what its fields say: the class, "In" and "Not in" for item sets, and the site's
  own order. A stored list of classes or templates now applies, in a browse block, an item pool and a bulk change, and the
  API takes such a list. Such a block or pool can now show fewer items.
- `romeka install` finishes on MariaDB. It stopped at migration 11. Run it again with this version: it goes on
  from there and keeps the data.
- The preview of a bulk delete works on MySQL and MariaDB. It answered an error there.
- API requests on a large collection take milliseconds on MariaDB 11. They could take seconds where most values belong to
  few properties. SQLite, MySQL and MariaDB 10 were not affected.
- Pages stay quick on SQLite while a long save runs. A signed-in page or a request with an API key could wait five seconds,
  and some then failed.
- A read that times out, or whose browser has gone, stops its query on SQLite and gives its database connection back.
- A database connection always goes back to the pool with no transaction open, so a save that was cut off cannot make
  later saves fail or get lost.
- A merge of tags stores the values, the history and the search rows together. A merge that stops changes nothing,
  and can be started again. Rows an earlier merge left wrong are put right when the index is rebuilt.
- The purge of the trash goes on past a file the store cannot delete. It keeps that record, tries it again at
  the next purge, and logs how many records it left and why. "Empty the trash" gives the number too.
- A restart during a conversion no longer leaves the file "being made" for ever. The next start takes the work up again,
  and after three interrupted tries the file is marked failed and can be retried. A worker or file check that ended
  without saying so no longer blocks the next one. A worker in another container is no longer mistaken for a stopped one.
  Update the server image and the office image together. SQLite only: MySQL and MariaDB keep the rule they had.
- A server that starts while an import or a bulk change runs in another container no longer ends its job. An import that
  was killed goes on up to two minutes after its last sign of life, not always at once.
- On a MySQL or MariaDB database, creating or saving records at the same moment as another person could answer an error, and
  an upload could leave a media without its description. Such writes are now stored. SQLite installations were not affected.
- Two people who save different pages at the same moment both get their page stored on MySQL and MariaDB. One could get an
  error. The same is true for a new page, a new site, and the delete of a page or a site.
- Two files sent to an import at the same moment both arrive. One could fail with a file store error.
- An import offers a structure only after it has looked at the files once, so "Use this structure"
  no longer stores an empty one.
- A file uploaded as the derivative worker ends gets its preview at once, not at the next upload or pass.
- A ZIP whose unpacking a restart cut off is unpacked again when the server starts.
- An account deleted while its edit is saved answers 404, also when the edit held a user setting.
- Long MP4 and QuickTime films are now read correctly. A film that browsers play is shown at once, without a needless
  copy. A long film whose sound browsers do not play now gets a copy. The fault began at a length of 14 to 30 minutes.
  Films over 2 GiB are read too. This is for new files. A film that has a copy keeps it, and a film already marked as
  playable is not looked at again. `romeka media derivatives -d DB --store DIR --redo video` decides the films with a
  copy again: a film that browsers play is then shown as it is, and its old copy stays in the file store, unused. All
  other film copies are made again, which takes as long as the first time, and a film has no copy to play until its new
  one is ready. Add `--media ID` for one film.
- `romeka media derivatives --redo` keeps the old access copy when it is stopped, or an import interrupts it, before the
  new one is ready. The old copy was deleted.
- `romeka media sweep --delete` asks for `--force` when the store and the database do not seem to belong together.
- A job whose process ended before the job did is marked as failed together with the reason.
- Two containers that write the same file at the same moment no longer share a temporary file.
- `deploy/smoke.sh` runs to its end on a healthy build.
- The logo and the banner picture of a public site show on all its pages: the lists, the records, the searches, the site's
  own index and "Page not found" too. A site with an empty menu marks its "Home" link as the current page only on its own
  index, not on every list and record.
- A large file added on an item page is copied into the store once, not twice, so a film is there in about half the time
  after its last byte. The step may take longer than `ROMEKA_REQUEST_TIMEOUT_SECS`, and it goes on when the browser is
  closed. An upload that was started before the update continues.
- An import or an undo that starts shows as started from its first moment.
- Only one worker writes for an import, and it says that it is alive also during one long record, so a slow import
  shows as running until it ends.
- An update of a site or a site page is stored whole or not at all, and keeps what another person saved in its other
  fields at the same moment. A list (people, item sets, pages) is replaced whole.
- An item type and its properties are stored together or not at all, and an update keeps what another person saved in its
  other fields at the same moment.
- A record and its search entry are stored together or not at all.
- A record is saved after its file is on the disk: uploads, assets and import records wait for the disk first. For it, an
  import takes 1 to 10 percent longer on an NVMe disk, and up to twice as long on a spinning disk when the photos are
  small. `romeka backup` also checks that an original is not empty, and `romeka media thumbnails` makes an empty
  thumbnail again.
- The files of deleted records move, or go, after the disk has the delete, and an undo puts records back after their
  files.
- A bulk change, a move to the trash or an undo that a restart cut short goes on by itself about two minutes after the
  start. One that somebody stopped stays stopped.
- The old captions of a file are kept before new ones replace them. When they cannot be kept, the import of the new ones
  is refused and the captions stay as they are.
- The first entry in a page's history says that it is the page as it was before history was kept, also when an older version
  stored it.
- The report of a bulk change opens also when it holds a reason that a newer version stored. The record is listed without
  the reason.
- On MySQL and MariaDB, a `romeka install` that was stopped part way can be run again and completes.
- A background job whose process ends early is marked as failed, with the reason, and the next one can start.

### Security

- An import, or the undo of one, stops when the person who started it may no longer do its work: the account is no longer
  an administrator, is deactivated, or is deleted. The log of the job says why. An administrator can run the import again
  or undo it.
- A media is shown only to a person who may see its item too, as in upstream: in reads, lists, counts, searches, links
  and page blocks. A visitor's lists and totals of media can be smaller than before.
- A private record is named only to a person who may see it: in a bulk edit preview, an item's history, the item sets of
  the advanced search form, the list of site pages on an item page, and the text of a linked record in a search or a
  browse list. The plain HTML a page block stores uses public titles from the next save of the page.
- A new password ends the person's other sessions, and `romeka user set-password` ends them all. API keys
  stay: revoke one with `romeka key revoke`. Upstream ends no session.
- A session that was signed out stays signed out, whatever requests were under way.
- An edit of an account writes only the fields it changes, so a password, role or activation set at the same moment stays.
- The full-text search index holds only what everyone who may open a record may read. A save, an import, a bulk edit, an undo
  and the index job now write the same row for a record. Rows written before this version stay as they are
  until the index is rebuilt: run the job once after the upgrade (operator guide, "Upgrade and roll back").
- `PUT /api/users/<id>` checks `update`, `change-role`, `change-role-admin` and `activate-user` as upstream's
  `UserAdapter` does: only an account that may change a role or an activation can set `o:role` or `o:is_active`.

## [0.2.1] - 2026-10-24

### Changed

- A server runs at most four job processes at once, and later jobs wait their turn in order. Each job opens
  its own database pool, so this bounds the connections a burst of jobs takes. A job still waiting when the
  server stops ends `error` with a log line.
- The server closes its database pool when it stops, so a SQLite file checkpoints its write-ahead log.

### Fixed

- An item, item set or media save replaced its values in separate statements. Two concurrent saves could leave
  the union of both value sets, and a failure halfway left a half-written resource. The values and their
  annotations are now replaced in one transaction.
- A tus upload chunk or delete that hit the request timeout released the upload's lock while its write went
  on, so a retried chunk could write the same part at once. The lock is now held until the write ends. The
  lock map kept an entry for every abandoned upload, and a client that stalled mid-chunk held a thread for as
  long as its connection stayed open. Both are fixed.
- The IIIF image size cache grew without a bound; it now starts over at 100,000 entries.
- Publication save and publish, the import run, and undo read a row and wrote from it in a plain transaction.
  On SQLite a commit in between failed them with `SQLITE_BUSY`; on MySQL the stale row was written back. They
  now take the write lock first.
- Undo overwrote an edit made between its check and its restore. It now keeps that resource as edited.
- Two concurrent tag promotions into one term list dropped each other's words, and a merge could too. A write
  planned from stale words is refused and planned again.
- Setting a password by key wrote back the whole user row, undoing a role or activation change made meanwhile,
  and one key could be used twice. The key and the password now change together, and only those columns.
- A rescan could replace the file index of an import that had started running. It is now refused while the
  import runs or is undone.
- Two concurrent writes of the same slug, email, prefix, namespace, local name or label answered the second
  with a 500 and the raw database message. It now gets the same 422 field error the write's check gives.

## [0.2.0] - 2026-10-24

### Added

- Import plan v3. A plan holds the archive as a tree: set levels, and series that each have their own
  pattern, lists and slot rules. The server reads a v2 plan and lifts it to one series; it stores and answers
  only v3 (`docs/import-v2.md`, "The plan").
- The import proposer. From the counts a scan gathers, the server proposes the tree, with the evidence for each
  choice as counts: folder levels, name parts, lists, what a list's rows describe, set candidates and pairing
  rules. The plan's `edits` keep the person's clicks, and the server replays them on each new proposal. A
  series also holds corrections (join two files, pair a row with a file, leave a row out), which the proposer
  offers and the derive reads as decisions.
- Simple has three steps: Structure, Check and Add. Structure shows the proposal as a tree, and each answer is
  one click. Advanced is the rule view of the same tree. The old Simple and Advanced addresses open Structure
  at the question they held. A folder's item type can come from a list column, per value. Every Advanced rule
  card has one value map control, and a list column's values can be cleaned.
- An import run that a server restart killed goes on by itself at boot, and a run the person stopped does
  not. A stopping server sends each job a TERM, and an import run then ends after its current record as
  `interrupted`.
- The add-media panel on an item's page: files, a link (a file to download, YouTube, oEmbed, an IIIF image or
  manifest) or pasted HTML. Files go up as resumable per-user uploads (`/api/romeka/uploads`, tus 1.0,
  migration 0009). The server answers the upload limits and probes a pasted link before a media is created.
- Every media kind is accepted and named (image, audio, video, PDF, document, model, captions, embed,
  manifest). The media list filters by kind. Camera RAW shows from its embedded preview. SVG is stored
  filtered. An asset takes any allowed file.
- Derivatives leave the request. A media create stores the original and queues its thumbnails and access copy
  in `romeka_media_derivative` (migration 0010). One worker drains the queue and yields to a running import.
  `romeka media derivatives` is the backfill, with `--retry`, `--redo` and `--media`.
- Access copies: an H.264/AAC MP4 for video and an AAC M4A for audio, up to 1080 lines on the short side; a
  full-size JPEG master for camera RAW and other image types; a PDF for an office document, through
  LibreOffice. The players, the readers and IIIF use the copy, and the original is never changed. Video gets a
  poster and a PDF its first page. A media page has a Retry for a failed copy.
- `deploy/compose.office.yaml` adds the office worker: the `office-tools` image (LibreOffice, `vips`,
  `libraw`, `ghostscript`) runs `romeka media derivatives --retry` hourly against the same database and
  store. A copy that failed 3 times stays failed.
- Notes on media: a W3C Web Annotation Protocol server under `/annotations/` (migration 0008). A note marks
  the whole file, a region of an image, a time range of audio or video, or a box on a video's frames over a
  time range (migration 0011). The admin media page draws and lists them; the item page annotates each file.
  Visitors see notes on the picture and listed under it.
- Captions are annotations, with a track per language. They import from WebVTT or SubRip with a dry run, serve
  as `captions.vtt`, and read as a transcript on the site. The last caption replace can be undone.
- IIIF: audio, video and PDF canvases; notes in manifests; a manifest per media; and IIIF Content Search 2.0
  over an item's notes (`/iiif/search/2/item/{id}`).
- The site: an item page shows its first file whole and the rest as a strip; a PDF reads in the page; a 3D
  model turns on request; `?t=` opens a player at that moment; the original downloads under its own name; a
  "Use elsewhere" block gives IIIF links, a citation and `og` meta.
- The admin media page shows the media itself. An oEmbed or HTML media renders in a sandboxed frame from
  `/api/romeka/media/{id}/render`, and an allow-listed provider's player and a YouTube video play in place.
- `romeka serve` and the CLI open a MySQL 8.0 or MariaDB 11 server with `--database-url` (or
  `ROMEKA_DATABASE_URL`). `backup` and `restore` refuse a server.
- The image builds a headless `ffmpeg` 7.1.5 with dav1d and x264 from pinned source
  ([`packaging/README.md`](packaging/README.md), The ffmpeg build).

- Describe: the admin's Vocabulary group becomes Describe, ordered around the work. Item types (resource templates)
  are a plain-words editor with a live preview of the item form, starter kinds and a class picker; a Fields page
  searches properties by meaning; Standards holds vocabularies, properties and classes as tabs, with a "?" that
  shows each term's stored definition. The old routes still open the right screen.
- The resource template drives the item, item set and media forms: its rows, labels, required and private flags,
  data types, default language and class. A write that misses a required template value answers 422, as upstream.
- Term lists: the Custom Vocab module built into core (`custom_vocab`, `/api/custom_vocabs`, `customvocab:<id>`
  data types), with a type-ahead picker in the item editor. Migration 0002.
- Tags: a Tags field writes plain `dcterms:subject` values; the Term lists page counts tags, merges look-alike
  spellings and promotes tags into a list.
- Import and update a vocabulary from an RDF file or URL, with a diff before an update. The URL fetch refuses
  private and loopback addresses on every redirect hop.
- Publish a term list (SKOS) or a vocabulary (RDFS/OWL) at `/vocab/<slug>/`, by content negotiation, with versions;
  a published term can only be added or deprecated. Migration 0003.
- Lessons: a short note the first time an action rests on a standard, once per user, with a "?" to recall it and a
  "Show lessons" switch in the user settings.
- Import v2 replaces the archive import below (`docs/import-v2.md`). One plan, saved as a draft, drives a folder
  on the server (`ROMEKA_ARCHIVE_ROOTS`, `name=path` pairs; `ROMEKA_ARCHIVE_ROOT` stays as the root named
  `archive`), files and ZIPs uploaded from the browser (tus, into the import's staging area), and lists (CSV,
  TSV, XLSX, XLS, ODS). The admin had a guided Simple mode (Your files, What we found, Your list, Where they go,
  Check, Add) and an Advanced mode with eight tabs; plan v3 below replaces both. Check counts flags by kind with a policy each (keep, repair, leave); only plan
  problems block a run. An import can create, append, revise, update, replace or delete, and a delete runs only
  with its count typed. Undo puts back what the import changed and keeps what was edited since, until
  `force`. The run, undo, rescan, unzip and staging sweep are jobs (`Romeka\Job\ImportRun`, `ImportUndo`,
  `ImportScan`, `ImportUnzip`, `ImportSweep`). `romeka import run`, `undo` and `list` are the command line's
  front end, with `--json` output and Ctrl-C as Stop; `romeka import csv` and `romeka import media` are gone.
  Migration 0006.
- Archive import (replaced by import v2 above; kept here as history): with `ROMEKA_ARCHIVE_ROOT` set, the admin's
  Import page (under Content) turned a server folder into items, item sets and media in seven steps: Folder (mark an example file name, or write a regex), Item sets, Item
  types, Sources (a CSV, read with detection and Windows-1252 repair, and EXIF tags), Grid (problems with bulk
  fixes, cell edits), Check (a dry run) and Run. The run and the undo are jobs (`Romeka\Job\ImportArchive`,
  `Romeka\Job\UndoImport`) in a `romeka job run` child, and the Jobs page shows their log while they run. The last
  import can be undone until the next one starts. TIFF originals get thumbnails. `romeka serve --store` and
  `romeka job run --store --base-url --archive-root` are new; `deploy/compose.archive.yaml` mounts a folder
  read-only. Migration 0005.
- Portainer stacks. `deploy/portainer/stack.yaml` faces the internet and gets its own certificate;
  `deploy/portainer/stack.proxy.yaml` serves plain HTTP behind a proxy that already terminates TLS.
  Neither builds an image or mounts a file from a checkout. `deploy/PORTAINER.md` is the runbook.
- Published images. The `image` workflow pushes `ghcr.io/micahchoo/romeka-s` and
  `ghcr.io/micahchoo/romeka-s-office-tools` on every push to `main` and every `v*` tag, and the
  `release` workflow publishes the GitHub release for a tag from this file.
- `ROMEKA_MODE=upgrade` runs the install and the schema migrations, then serves, for a host with no
  easy one-off container.
- `ROMEKA_TRUSTED_PROXIES` names the proxies in front of the origin whose `X-Forwarded-For` it believes.

### Changed

- The phone nav strip keeps the active link in view when a link appears after the first render, as the Import
  link does once its probe answers.

- Corrected the pages that still called the golden fixtures missing and two `omeka-api` test targets
  red: the fixtures are at [`fixtures/api/`](fixtures/api/README.md), `docs/gen/check_wire.py` reads
  them and exits non-zero on an empty set, and the README's "What is not ported" now names the admin
  SPA gaps.
- Added the one-way rule for site pages to [`docs/compat.md`](docs/compat.md): a page made here
  must show the same content in upstream, and a block this product adds is stored under an upstream
  layout with a generated plain rendering.
- Added two rows to [`docs/compat.md`](docs/compat.md) for the deliberate differences: a write that
  names an unknown property term answers 422, and `GET /api` answers JSON-LD rather than HTML.

### Fixed

- The login limit could be dodged. Caddy passed a client's own `X-Real-IP` through, and the server
  reads that header first, so a caller could name a fresh address on every attempt. Caddy now sets it
  from the client address it saw (`deploy/Caddyfile`).
- A list sent again in place of another may be a workbook. The server now reads the new file's header
  (`POST …/sheets/header`); the admin read it as CSV text and refused every `.xlsx`, `.xls` and `.ods`.
- An admin edit no longer removes an item from its sites, a media save no longer erases its values, and
  `resource:item` types and URI languages survive a save.
- Upstream drops a blank literal or URI value, and reads a URI value's language from `o:lang`; so does the port.
- Vocabulary terms are case-sensitive, as upstream's are (migration 0004): FOAF stores both `givenName` and
  `givenname`. The default vocabularies install from upstream's RDF files, and `romeka install` corrects an older
  install's FOAF labels and comments.
- The admin shell keeps its header and nav at their own height on a phone, and the nav strip scrolls to the active
  link; a fieldset no longer overflows a 375 px screen.
- A site page renders its normal or grid layout and each block's `layout_data` (grid position and
  span, class, alignment, sizes, padding, background colour) with upstream's markup.
- A block's `o:attachment` is read, written and rendered. A missing item, or a media that is not the
  item's, is stored as null, as upstream's `hydrateAttachments` does.
- A `PATCH` that names no value object keeps every stored value; one that names a valid value still
  replaces the whole set, as upstream's `ValueHydrator` does.
- Every reference a body names resolves before the first write, so a refused reference leaves the
  stored row untouched and answers the 404 `findEntity` throws.
- A site `PUT` removes every page its `o:page` list omits, and so does a `PATCH` that carries the
  member.
- A `DELETE` answers the detached entity, with `o:id` null and `@id` the collection URL, the shape
  `Api\Manager::finalize` renders after the flush.
- The admin's delete controls consume that detached answer, so the twelve `delete*` methods return
  `void` and the boundary only checks the shape (`assertDetached` in `web/admin/src/api/parse.ts`).
- An email that is not `local-part@hostname` answers the Laminas `INVALID_FORMAT` message.
- The `id` filter narrows every entity collection, and `resource_classes` and `properties` read
  `term`, `vocabulary_prefix` and `vocabulary_namespace_uri`.
- A non-numeric `page` leaves a list unbounded, because `SetBrowseDefaults` writes `page=1` only
  when the caller sent none.
- `api_resources`, `data_types` and `modules` answer no `Omeka-S-Total-Results` header and ignore
  the page window, because their adapter answers a plain `Response`.
- The `Link` header renders nested and repeated parameters the way Laminas does, through the
  request array `read/php.rs` rebuilds.
- Text sorts order through one case-fold rule (`repos::compare_text_ci` in `omeka-db`) that matches
  SQLite's `COLLATE NOCASE`, so a Rust comparator and a `COLLATE NOCASE` clause agree.
- A value object's `@annotation` reads and writes a `value_annotation` resource, dropped when the
  value that carried it leaves the set.

### Security

- `rustls-webpki` 0.103.16 and `webpki-roots` 1.0.11 stop trusting the distrusted emSign
  intermediates (RUSTSEC-2026-0382, RUSTSEC-2026-0381). They verify every outbound TLS connection:
  link probes, IIIF and oEmbed fetches, SMTP.
- `ctutils` 0.4.5, under the S3 request signing, generates its masks without a branch on the secret
  (RUSTSEC-2026-0385).

## [0.1.0] - 2026-10-17

The import. Romeka S is the Omeka S port's tree under its own name, with the same data model, the
same `/api` surface and the same license as upstream Omeka S, forked at
`5e413f009c447f4b587803ab23a9cec7d228f6e8` (see [`NOTICE`](NOTICE)).

### Added

- The account flows. Sign in and sign out on the admin header, with the session held in a
  server-side row behind an `HttpOnly`, `SameSite=Lax` cookie; `GET /api/me` as the session probe;
  the invite and forgot-password links; and the set-password page behind its one-time key. With no
  SMTP relay configured, the invite and reset links are written to the server log and returned to
  the administrator, so an installation without mail onboards people anyway
  ([`crates/omeka-server/README.md`](crates/omeka-server/README.md), Accounts).
- The admin sign-in panel carries both forms: the API key pair and the password login.
- Set-password and forgot are their own lazy chunks, so a reader of an admin page downloads neither.
