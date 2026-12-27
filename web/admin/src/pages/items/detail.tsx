import type { ReactElement } from 'react';
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { api } from '../../api/client';
import { listMediaForItem } from '../../api/media';
import { currentUser, subscribeSession } from '../../api/session';
import type { DataType, Item, ItemId, ItemSetId, Media, MediaId, ResourceTemplate, SiteId, User, UserId } from '../../api/types';
import { fromBrowserEntry, fromDrop } from '../../app/upload/pick';
import type { Picked } from '../../app/upload/pick';
import { formatDateTime } from '../../app/format';
import { ErrorNotice } from '../../app/errors';
import { lazyPart } from '../../app/lazy-part';
import { MediaImage, MediaKindBadge } from '../../app/media-image';
import { mediaName, previewImageUrl, previewLinkUrl } from '../../app/media';
import { useAsync } from '../../app/useAsync';
import { writtenItems } from '../../app/written';
import { hashQuery, useHash } from '../../app/router';
import { useTranslator } from '../../i18n';
import { loadClassesAndStandards, namedClasses } from '../../app/class-choices';
import type { NamedClass } from '../../app/class-choices';
import { useClassNamesOf } from './browse-options';
import { ownerNameOf, userNames } from './labels';
import { loadItemOptions } from './form';
import { ItemValues } from './item-values';
import { annotateHref, mediaHref } from '../media/annotations/link';
import { useItemNotes } from './notes/use-item-notes';
import { previewHref, previewIdOf } from './preview/url';
import { parseWalk } from './walk';
import { saveNextHref, useWalk, WalkLine } from './walk-line';
import { setPlaceHref } from '../item-sets/facts';
import { TrashOpener } from '../trash/opener';
import { annotations } from '../../i18n/namespaces/annotations';
import { common } from '../../i18n/namespaces/common';
import { resources } from '../../i18n/namespaces/resources';

const MEDIA_PER_PAGE = 100;
const OUTLINE_MS = 600;

/**
 * Loaded the first time the panel opens, so an item page that nobody adds to
 * pays none of the panel's code.
 */
const AddMediaPanel = lazyPart(() => import('./add-media/panel').then((module) => module.default));

/** The notes summary and the grouped list: their own chunk (`notes/`). */
const ItemNotesSections = lazyPart(() => import('./notes/item-notes').then((module) => module.ItemNotesSections));

/** "Linked from": its own chunk, shared with the set card. */
const LinkedFrom = lazyPart(() => import('./linked-from').then((module) => module.default));

/** History: its own chunk, loaded when the person opens it. */
const ItemHistory = lazyPart(() => import('./history').then((module) => module.default));

/** The file viewer: its own chunk, and the media page's stage loads inside it. */
const MediaViewer = lazyPart(() => import('./preview/viewer').then((module) => module.MediaViewer));

/** The roles whose create the server accepts (`write/access.rs`), before the item check. */
const ADDING_ROLES: readonly string[] = ['author', 'reviewer', 'editor', 'site_admin', 'global_admin'];

/**
 * The item `PUT`'s check (`write/access.rs`, `authorize_resource`), which a media create
 * (`write/media.rs`'s `item()`) and the history read both ask. An unknown session shows the
 * control, because the server decides and the key may carry the right; a known role answers here.
 */
const mayUpdateItem = (item: Item, user: User | null): boolean => {
  if (user === null) {
    return true;
  }
  if (!ADDING_ROLES.includes(user.role)) {
    return false;
  }
  return user.role !== 'author' || item.owner?.id === user.id;
};

/** The reads the record needs beside it: its media and the labels of its refs. */
interface ItemReads {
  readonly media: readonly Media[];
  readonly mediaTotal: number;
  readonly ownerNames: ReadonlyMap<UserId, string>;
  /** Every class, so the record's class is told apart from each namesake. */
  readonly classes: readonly NamedClass[];
  readonly dataTypes: readonly DataType[];
}

/** The label maps before their reads answer, so a ref falls back to `#id`. */
const NO_NAMES: ReadonlyMap<UserId, string> = new Map();
const NO_CLASSES: readonly NamedClass[] = [];

const isFileDrag = (event: DragEvent): boolean =>
  event.dataTransfer !== null && Array.from(event.dataTransfer.types).includes('Files');

const NO_MEDIA: readonly Media[] = [];
const NO_DATA_TYPES: readonly DataType[] = [];

/** The names of what the item points at, each read as the caller: a ref it may not read is left out. */
interface ItemPlaces {
  readonly template: ResourceTemplate | null;
  readonly sets: readonly { readonly id: ItemSetId; readonly title: string | null }[];
  readonly sites: readonly { readonly id: SiteId; readonly title: string }[];
}

const idList = (refs: readonly { readonly id: number }[]): string => refs.map((ref) => String(ref.id)).join(',');

const loadPlaces = async (item: Item): Promise<ItemPlaces> => {
  const [template, sets, sites] = await Promise.all([
    item.resourceTemplate === null ? Promise.resolve(null) : api.getResourceTemplate(item.resourceTemplate.id),
    item.itemSets.length === 0
      ? Promise.resolve([])
      : api.listItemSets({ id: idList(item.itemSets), perPage: item.itemSets.length }).then((page) => page.items),
    item.sites.length === 0
      ? Promise.resolve([])
      : api.listSites({ id: idList(item.sites), perPage: item.sites.length }).then((page) => page.items),
  ]);
  return {
    template,
    sets: sets.map((set) => ({ id: set.id, title: set.title })),
    sites: sites.map((site) => ({ id: site.id, title: site.title })),
  };
};

/** A list of links, one per entry, or a fallback when the list is empty or still loading. */
const LinkList = ({
  links,
  empty,
}: {
  readonly links: readonly { readonly key: number; readonly href: string; readonly text: string }[] | null;
  readonly empty: string;
}): ReactElement => {
  if (links === null) {
    return <>…</>;
  }
  if (links.length === 0) {
    return <>{empty}</>;
  }
  return (
    <ul className="fact-links">
      {links.map((link) => (
        <li key={link.key}>
          <a href={link.href}>{link.text}</a>
        </li>
      ))}
    </ul>
  );
};

/** One media of the item: the image links to the original file. */
const MediaCard = ({
  media,
  outlined,
  count,
  writable,
  onPreview,
}: {
  readonly media: Media;
  readonly outlined: boolean;
  /** The file's note count, or null while the notes read is in flight. */
  readonly count: number | null;
  /** Whether this reader may write this file's notes, or null while unknown. */
  readonly writable: boolean | null;
  readonly onPreview: (media: Media) => void;
}): ReactElement => {
  const { t } = useTranslator(common, resources, annotations);
  const href = previewLinkUrl(media);
  const url = previewImageUrl(media);
  const image = <MediaImage media={media} url={url} className="media-card-image" lazy />;
  const hasNotes = count !== null && count > 0;
  return (
    <figure className={outlined ? 'media-card media-card-new' : 'media-card'}>
      {href === null || url === null ? (
        image
      ) : (
        <a href={href} target="_blank" rel="noreferrer">
          {image}
        </a>
      )}
      <figcaption className="media-card-caption">
        {mediaName(media) ?? t('common.untitled')}
        <span className="media-card-meta">
          <MediaKindBadge media={media} />
          {media.mediaType === null ? null : <span>{media.mediaType}</span>}
        </span>
        <span className="media-card-actions">
          {hasNotes ? (
            <span className="media-card-notes">
              {t(count === 1 ? 'notes.cardCountOne' : 'notes.cardCount', { count })}
            </span>
          ) : null}
          {writable === true ? (
            <a className="media-card-action" href={annotateHref(media.id)}>
              {t('notes.cardAnnotate')}
            </a>
          ) : writable === false && hasNotes ? (
            <a className="media-card-action" href={mediaHref(media.id)}>
              {t('notes.cardNotes')}
            </a>
          ) : null}
          <button
            type="button"
            className="media-card-action"
            data-preview-for={String(media.id)}
            onClick={() => {
              onPreview(media);
            }}
          >
            {t('notes.cardPreview')}
          </button>
        </span>
      </figcaption>
    </figure>
  );
};

/** Files dragged over the whole window: the media section outlines and takes the drop. */
const useWindowFiles = (
  enabled: boolean,
  onDropFiles: (picked: Picked) => void,
): { readonly count: number | null } => {
  const [count, setCount] = useState<number | null>(null);
  const depth = useRef(0);

  useEffect(() => {
    if (!enabled) {
      return;
    }
    const enter = (event: DragEvent): void => {
      if (!isFileDrag(event)) {
        return;
      }
      event.preventDefault();
      depth.current += 1;
      const transfer = event.dataTransfer;
      setCount(transfer === null ? 1 : Array.from(transfer.items).filter((item) => item.kind === 'file').length);
    };
    const over = (event: DragEvent): void => {
      if (isFileDrag(event)) {
        event.preventDefault();
      }
    };
    const leave = (): void => {
      depth.current -= 1;
      if (depth.current <= 0) {
        depth.current = 0;
        setCount(null);
      }
    };
    const drop = (event: DragEvent): void => {
      if (!isFileDrag(event)) {
        return;
      }
      event.preventDefault();
      depth.current = 0;
      setCount(null);
      // The items are readable only inside this handler.
      const transfer = event.dataTransfer;
      const entries = Array.from(transfer?.items ?? [], (item) => (item.kind === 'file' ? fromBrowserEntry(item.webkitGetAsEntry()) : null));
      const files = Array.from(transfer?.files ?? []);
      void fromDrop(entries, files).then(onDropFiles);
    };
    window.addEventListener('dragenter', enter);
    window.addEventListener('dragover', over);
    window.addEventListener('dragleave', leave);
    window.addEventListener('drop', drop);
    return () => {
      window.removeEventListener('dragenter', enter);
      window.removeEventListener('dragover', over);
      window.removeEventListener('dragleave', leave);
      window.removeEventListener('drop', drop);
    };
  }, [enabled, onDropFiles]);

  return { count };
};

/** History, folded until opened; its chunk and its read wait for the first open. */
const HistoryFold = ({
  item,
  onSaved,
}: {
  readonly item: ItemId;
  readonly onSaved: (item: Item) => void;
}): ReactElement => {
  const { t } = useTranslator(resources);
  const [open, setOpen] = useState(false);
  return (
    <details
      className="item-history-fold"
      onToggle={(event) => {
        setOpen(event.currentTarget.open);
      }}
    >
      <summary>
        <h2>{t('itemHistory.heading')}</h2>
      </summary>
      {open ? (
        <ItemHistory fallback={null} item={item} onSaved={onSaved} />
      ) : null}
    </details>
  );
};

export const ItemDetail = ({ itemId }: { readonly itemId: ItemId }): ReactElement => {
  const { t, locale } = useTranslator(common, resources, annotations);
  const user = useSyncExternalStore(subscribeSession, currentUser);
  // A create hands its record to this page, so the heading and the fields
  // render without reading the item back.
  const [seeded] = useState(() => writtenItems.take(itemId));
  const itemState = useAsync(
    () => (seeded === null ? api.getItem(itemId) : Promise.resolve(seeded)),
    [itemId],
  );
  // The media and the label lookups are separate reads: the record renders as
  // soon as it is known and these fill in when they answer.
  const readsState = useAsync(async (): Promise<ItemReads> => {
    const [media, users, standards, dataTypes] = await Promise.all([
      listMediaForItem(api, itemId, { perPage: MEDIA_PER_PAGE }),
      api.listUsers({ perPage: 100 }),
      loadClassesAndStandards(),
      api.listDataTypes({ perPage: 100 }),
    ]);
    return {
      media: media.items,
      mediaTotal: media.total,
      ownerNames: userNames(users.items),
      classes: namedClasses(standards.classes, standards.vocabularies),
      dataTypes: dataTypes.items,
    };
  }, [itemId]);
  // A save replaces the read view without a refetch, so the editor and the
  // record above it agree until the next navigation.
  const [edited, setEdited] = useState<Item | null>(null);
  const shownItem = edited ?? (itemState.status === 'ready' ? itemState.data : null);
  const placesState = useAsync(
    () => (shownItem === null ? Promise.resolve(null) : loadPlaces(shownItem)),
    [shownItem],
  );
  const classNamesById = useClassNamesOf(readsState.status === 'ready' ? readsState.data.classes : NO_CLASSES);
  const [panelOpen, setPanelOpen] = useState(false);
  const [added, setAdded] = useState<readonly Media[]>([]);
  const [outlined, setOutlined] = useState<MediaId | null>(null);
  const [incoming, setIncoming] = useState<Picked | null>(null);
  const onDropFiles = useCallback((picked: Picked) => {
    setIncoming(picked);
    setPanelOpen(true);
  }, []);
  const { count: dropCount } = useWindowFiles(readsState.status === 'ready', onDropFiles);

  useEffect(() => {
    if (outlined === null) {
      return;
    }
    const timer = setTimeout(() => {
      setOutlined(null);
    }, OUTLINE_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [outlined]);

  const onAdded = useCallback((media: Media) => {
    setAdded((current) => (current.some((entry) => entry.id === media.id) ? current : [...current, media]));
    setOutlined(media.id);
  }, []);

  // One list for the cards, the notes read and the viewer, so a media added on
  // this page joins all three without another read.
  const baseMedia = readsState.status === 'ready' ? readsState.data.media : NO_MEDIA;
  const media = useMemo(
    () => [
      ...baseMedia,
      ...added.filter((entry) => !baseMedia.some((known) => known.id === entry.id)),
    ],
    [baseMedia, added],
  );
  const itemNotes = useItemNotes(itemId, media);

  // The viewer is URL state: `?preview=<media>` opens it and a hash without it
  // (Back, or the close button) closes it.
  const hash = useHash();
  const [preview, setPreview] = useState<MediaId | null>(() => previewIdOf(window.location.hash));
  const query = hashQuery(hash);
  const walk = useWalk(itemId, parseWalk(query));
  const [openedToEdit] = useState(() => query.get('edit') === '1');
  const [editing, setEditing] = useState(openedToEdit);
  // The form's lists do not depend on the record: a page opened to edit asks for both at once.
  const optionsState = useAsync(() => (editing ? loadItemOptions() : Promise.resolve(null)), [editing]);
  const [justSaved, setJustSaved] = useState(false);
  const editButton = useRef<HTMLButtonElement>(null);
  const closeEditor = useCallback(() => {
    setEditing(false);
    editButton.current?.focus();
  }, []);
  const onEditorSaved = useCallback(
    (saved: Item) => {
      setEdited(saved);
      setJustSaved(true);
      closeEditor();
    },
    [closeEditor],
  );
  const lastPreview = useRef<MediaId | null>(null);
  useEffect(() => {
    setPreview(previewIdOf(hash));
  }, [hash]);
  // Closing returns the keyboard to the card the viewer opened on.
  useEffect(() => {
    if (preview !== null) {
      lastPreview.current = preview;
      return;
    }
    const id = lastPreview.current;
    if (id === null) {
      return;
    }
    lastPreview.current = null;
    const trigger = document.querySelector(`[data-preview-for="${String(id)}"]`);
    if (trigger instanceof HTMLElement) {
      trigger.focus();
    }
  }, [preview]);

  if (itemState.status === 'loading') {
    return <p role="status">{t('list.loading', { resource: t('resource.items') })}</p>;
  }
  if (itemState.status === 'error') {
    return <ErrorNotice error={itemState.error} />;
  }

  const reads = readsState.status === 'ready' ? readsState.data : null;
  const item = edited ?? itemState.data;
  const ownerName = ownerNameOf(reads?.ownerNames ?? NO_NAMES, item.owner);
  const classLabel =
    item.resourceClass === null
      ? null
      : (classNamesById.get(item.resourceClass.id) ?? `#${String(item.resourceClass.id)}`);
  const adding = mayUpdateItem(item, user);
  const places = placesState.status === 'ready' ? placesState.data : null;
  // A failed read of the names falls back to the ids, so the rows still say where the item is.
  const failed = placesState.status === 'error';
  const templateText =
    item.resourceTemplate === null
      ? t('common.none')
      : (places?.template?.label ?? (failed || places !== null ? `#${String(item.resourceTemplate.id)}` : '…'));
  const setLinks = failed
    ? item.itemSets.map((ref) => ({ key: ref.id, href: setPlaceHref(ref.id), text: `#${String(ref.id)}` }))
    : (places?.sets.map((set) => ({ key: set.id, href: setPlaceHref(set.id), text: set.title ?? t('common.untitled') })) ?? null);
  const siteLinks = failed
    ? item.sites.map((ref) => ({ key: ref.id, href: `#/sites/${String(ref.id)}`, text: `#${String(ref.id)}` }))
    : (places?.sites.map((site) => ({ key: site.id, href: `#/sites/${String(site.id)}`, text: site.title })) ?? null);
  const mediaTotal = reads === null ? 0 : reads.mediaTotal + Math.max(0, media.length - reads.media.length);

  const openPreview = (entry: Media): void => {
    setPreview(entry.id);
    // A pushed entry, so Back closes the viewer (`preview/url.ts`).
    window.location.hash = previewHref(item.id, hashQuery(window.location.hash), entry.id);
  };
  /** Another file in the viewer: the address changes, the history entry stays. */
  const showPreview = (id: MediaId): void => {
    setPreview(id);
    lastPreview.current = id;
    window.history.replaceState(null, '', previewHref(item.id, hashQuery(window.location.hash), id));
  };
  const closePreview = (): void => {
    setPreview(null);
    // The entry the viewer pushed becomes the item page's own URL again.
    window.history.replaceState(null, '', previewHref(item.id, hashQuery(window.location.hash), null));
  };

  return (
    <section>
      {walk === null ? null : <WalkLine found={walk} />}
      <div className="item-head">
        <h2>{item.title ?? t('common.untitled')}</h2>
        <button
          type="button"
          ref={editButton}
          className="edit-toggle"
          aria-expanded={editing}
          onClick={() => {
            setJustSaved(false);
            setEditing(!editing);
          }}
        >
          {t('items.editLabel')}
        </button>
      </div>
      <dl className="item-facts">
        <dt>{t('column.id')}</dt>
        <dd>{item.id}</dd>
        <dt>{t('media.visibility')}</dt>
        <dd>{item.isPublic ? t('common.public') : t('common.private')}</dd>
        <dt>{t('column.class')}</dt>
        <dd>{classLabel ?? t('common.none')}</dd>
        <dt>{t('field.resourceTemplate')}</dt>
        <dd>{templateText}</dd>
        <dt>{t('items.inItemSets')}</dt>
        <dd>
          <LinkList links={setLinks} empty={t('common.none')} />
        </dd>
        <dt>{t('items.inSites')}</dt>
        <dd>
          <LinkList links={siteLinks} empty={t('common.none')} />
        </dd>
        <dt>{t('column.owner')}</dt>
        <dd>{ownerName ?? t('common.noOwner')}</dd>
        <dt>{t('column.created')}</dt>
        <dd>{formatDateTime(item.created, locale)}</dd>
        <dt>{t('column.modified')}</dt>
        <dd>{item.modified === null ? t('common.never') : formatDateTime(item.modified, locale)}</dd>
      </dl>

      <ItemValues
        item={item}
        template={places?.template ?? null}
        dataTypes={reads?.dataTypes ?? NO_DATA_TYPES}
        editing={editing}
        options={optionsState}
        justSaved={justSaved}
        openedToEdit={openedToEdit}
        onSaved={onEditorSaved}
        onCancel={closeEditor}
        saveNext={walk === null ? null : saveNextHref(walk)}
      />

      {readsState.status === 'error' ? (
        <ErrorNotice error={readsState.error} />
      ) : reads === null ? (
        <p role="status">{t('list.loading', { resource: t('resource.media') })}</p>
      ) : (
        <div className={dropCount === null ? 'item-media' : 'item-media item-media-drop'}>
          <div className="item-media-head">
            <h2>{t('items.mediaHeading', { count: mediaTotal })}</h2>
            {adding ? (
              <button
                type="button"
                aria-expanded={panelOpen}
                onClick={() => {
                  setPanelOpen(!panelOpen);
                }}
              >
                {panelOpen ? t('items.closeAddMedia') : t('items.addMedia')}
              </button>
            ) : (
              <p className="item-media-note">{t('items.mayNotAdd')}</p>
            )}
          </div>

          {dropCount === null ? null : (
            <p className="item-media-drop-note" role="status">
              {dropCount === 1 ? t('items.dropToAddOne') : t('items.dropToAdd', { count: dropCount })}
            </p>
          )}

          {panelOpen && adding ? (
            <AddMediaPanel
              fallback={<p role="status">{t('list.loading', { resource: t('resource.media') })}</p>}
              item={item}
              onAdded={onAdded}
              onClose={() => {
                setPanelOpen(false);
              }}
              incoming={incoming}
              onIncoming={() => {
                setIncoming(null);
              }}
            />
          ) : null}

          {media.length === 0 ? (
            <p className="item-media-empty">{t('items.noMediaYet')}</p>
          ) : (
            <ul className="media-grid">
              {media.map((entry) => (
                <li key={entry.id}>
                  <MediaCard
                    media={entry}
                    outlined={outlined === entry.id}
                    count={itemNotes.count(entry.id)}
                    writable={itemNotes.writable(entry.id)}
                    onPreview={openPreview}
                  />
                </li>
              ))}
            </ul>
          )}

          {media.length === 0 ? null : (
            <ItemNotesSections
              fallback={
                <p className="item-notes-status" role="status">
                  {t('notes.loading')}
                </p>
              }
              media={media}
              state={itemNotes.state}
              totalFiles={mediaTotal}
              onRetry={itemNotes.retry}
            />
          )}
        </div>
      )}

      {preview === null ? null : (
        <MediaViewer
          fallback={null}
          files={media}
          mediaId={preview}
          writable={itemNotes.writable(preview)}
          onShow={showPreview}
          onClose={closePreview}
        />
      )}

      <h2>{t('linkedFrom.heading')}</h2>
      <LinkedFrom fallback={<p role="status">{t('linkedFrom.loading')}</p>} target={item.id} />

      {adding ? <HistoryFold item={item.id} onSaved={setEdited} /> : null}

      <TrashOpener
        label={t('items.deleteLabel')}
        target={{ of: 'items', id: item.id }}
        name={item.title ?? t('items.rowName', { id: item.id })}
      />
    </section>
  );
};
