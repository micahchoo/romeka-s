/**
 * `Admin/ItemController::browseAction`: the Items browse screen. The query
 * lives in the URL (`browse.ts`), so a reload, a bookmark or a link sent to a
 * colleague opens the same slice. The option lists load once; a page, filter or
 * sort change is one `/api/items` request.
 */
import type { ReactElement, RefObject } from 'react';
import { Suspense, lazy, useEffect, useRef, useState } from 'react';
import { api } from '../../api/client';
import { placesApi } from '../../api/places';
import type { ApiPage, Item, ItemId } from '../../api/types';
import { useSession } from '../../app/auth';
import { ErrorNotice } from '../../app/errors';
import { Pager } from '../../app/list';
import { hashQuery, parseHash, replaceHashQuery } from '../../app/router';
import { useAsync } from '../../app/useAsync';
import type { AsyncState } from '../../app/useAsync';
import { useSettled } from '../../app/useSettled';
import { useMay } from '../../app/may';
import { offeredTo, PAGES } from '../../app/pages';
import { useTranslator } from '../../i18n';
import { common } from '../../i18n/namespaces/common';
import { resources } from '../../i18n/namespaces/resources';
import { BulkEditBar } from './BulkEditBar';
import { BulkSiteActions } from './BulkSiteActions';
import {
  activeFilters,
  browseQuery,
  chosenId,
  formatBrowse,
  parseBrowse,
  savedQuery,
  withFilters,
  withoutFilter,
  withoutFilters,
} from './browse';
import type { BrowseFilters, ItemBrowse, View } from './browse';
import { loadBrowseOptions, NO_OPTIONS } from './browse-options';
import type { BrowseOptions } from './browse-options';
import { CsvDownload } from './csv-download';
import { FilterBar } from './FilterBar';
import { FilterChips, useFilterWords } from './FilterChips';
import { ItemsGrid } from './ItemsGrid';
import { ItemsTable } from './ItemsTable';
import type { ChipCounts } from './item-type-chips';
import { LinksCard, useLinksPlace } from './links-card';
import { SetCard, SetEmpty, useSetPlace } from './set-card';
import { IDENTIFIER, propertyOf, useSetHasIdentifier } from './sort-fields';
import type { ItemsViewProps } from './ItemsTable';
import { TrashedHere } from '../trash/here';
import { itemPageHref } from './walk';
import './browse.css';

/** "Save this list", or the saved list's name with Rename and Delete: its own chunk. */
const SavedListBar = lazy(() => import('./saved-lists'));

const VIEW_KEY = 'romeka.items.view';
const SEARCH_SETTLE_MS = 300;

/** The view this reader chose last, or the table. Storage may be absent or refuse. */
const rememberedView = (): View => {
  try {
    return window.localStorage.getItem(VIEW_KEY) === 'grid' ? 'grid' : 'table';
  } catch {
    return 'table';
  }
};

const rememberView = (view: View): void => {
  try {
    window.localStorage.setItem(VIEW_KEY, view);
  } catch {
    // A refused write only loses the default for next time.
  }
};

/** The last page that loaded, kept on screen while the next one loads. */
const useLastPage = <T,>(state: AsyncState<T>): T | null => {
  const [last, setLast] = useState<T | null>(null);
  if (state.status === 'ready' && state.data !== last) {
    setLast(state.data);
  }
  return state.status === 'ready' ? state.data : last;
};

/** `/` moves focus to the search box, unless the reader is typing in a field. */
const useSlashFocus = (target: RefObject<HTMLInputElement | null>): void => {
  useEffect(() => {
    const onKey = (event: KeyboardEvent): void => {
      const at = event.target;
      const typing =
        at instanceof HTMLElement &&
        (at.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(at.tagName));
      if (event.key === '/' && !typing && !event.ctrlKey && !event.metaKey && !event.altKey) {
        event.preventDefault();
        target.current?.focus();
      }
    };
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('keydown', onKey);
    };
  }, [target]);
};

/** The browse state, its URL, and the search box draft that settles into it. */
const useBrowseState = () => {
  const [state, setState] = useState<ItemBrowse>(() =>
    parseBrowse(hashQuery(window.location.hash), rememberedView()),
  );
  const [draft, setDraft] = useState(state.filters.search);
  const settled = useSettled(draft, SEARCH_SETTLE_MS);

  useEffect(() => {
    replaceHashQuery('items', formatBrowse(state));
  }, [state]);

  useEffect(() => {
    const search = settled.trim();
    setState((current) => (current.filters.search === search ? current : withFilters(current, { search })));
  }, [settled]);

  // A link to another slice while the list is open (the nav's Items link, an
  // address typed by hand) changes only the hash, so the list reads it again.
  useEffect(() => {
    const onHash = (): void => {
      const route = parseHash(window.location.hash);
      if (route?.page !== 'items' || route.param !== null) {
        return;
      }
      const next = parseBrowse(hashQuery(window.location.hash), rememberedView());
      setState(next);
      setDraft(next.filters.search);
    };
    window.addEventListener('hashchange', onHash);
    return () => {
      window.removeEventListener('hashchange', onHash);
    };
  }, []);

  /**
   * Every change but typing. A change that sets the search puts its text in the
   * box; any other change leaves text the reader is still typing alone.
   */
  const apply = (next: ItemBrowse): void => {
    if (next.filters.search !== state.filters.search) {
      setDraft(next.filters.search);
    }
    setState(next);
  };
  return { state, draft, setDraft, apply };
};

/** Why the list is empty: a set with no items yet, filters that match nothing, or no items at all. */
type Emptiness = 'set' | 'filtered' | 'none';

const EmptyList = ({ emptiness, onClearAll }: { readonly emptiness: Emptiness; readonly onClearAll: () => void }): ReactElement => {
  const { t } = useTranslator(common, resources);
  const may = useMay();
  const role = useSession()?.role ?? null;
  if (emptiness === 'set') {
    return <SetEmpty />;
  }
  return emptiness === 'filtered' ? (
    <p className="items-empty">
      {t('browse.noMatch')}{' '}
      <button type="button" onClick={onClearAll}>
        {t('browse.clearAll')}
      </button>
    </p>
  ) : (
    <p className="items-empty">
      {t('browse.noItems')} {may('create', 'items') ? <a href="#/items/new">{t('items.add')}</a> : null}{' '}
      {offeredTo(PAGES.import, role) ? <a href="#/import">{t('browse.import')}</a> : null}
    </p>
  );
};

interface ResultsProps {
  readonly page: ApiPage<Item>;
  /** The next page is loading; this one stays on screen, dimmed. */
  readonly busy: boolean;
  readonly view: View;
  /** The match count line; the set or links card states it in its place. */
  readonly showCount: boolean;
  readonly emptiness: Emptiness;
  readonly viewProps: Omit<ItemsViewProps, 'items'>;
  readonly onClearAll: () => void;
  readonly onPage: (page: number) => void;
}

const Results = ({ page, busy, view, showCount, emptiness, viewProps, onClearAll, onPage }: ResultsProps): ReactElement => {
  const { t, number } = useTranslator(common, resources);
  return (
    <div className="items-results" aria-busy={busy}>
      {showCount ? (
        <p className="items-count" aria-live="polite">
          {page.total === 1 ? t('browse.matchOne') : t('browse.matchMany', { count: number(page.total) })}
        </p>
      ) : null}
      {page.items.length === 0 ? (
        <EmptyList emptiness={emptiness} onClearAll={onClearAll} />
      ) : view === 'grid' ? (
        <ItemsGrid items={page.items} {...viewProps} />
      ) : (
        <ItemsTable items={page.items} {...viewProps} />
      )}
      <Pager page={page.page} lastPage={page.lastPage} total={page.total} label={t('resource.items')} onPage={onPage} />
    </div>
  );
};

export const ItemsList = (): ReactElement => {
  const { t } = useTranslator(common, resources);
  const { state, draft, setDraft, apply } = useBrowseState();
  const [picked, setPicked] = useState<readonly ItemId[]>([]);
  const searchRef = useRef<HTMLInputElement>(null);
  useSlashFocus(searchRef);

  const optionsState = useAsync(loadBrowseOptions, []);
  const query = browseQuery(state);
  /** Bumped when a bulk change ends, so the page shows what it wrote. */
  const may = useMay();
  const [revision, setRevision] = useState(0);
  // A bulk change can change classes, so the used classes follow the revision.
  const usedClassesState = useAsync(() => placesApi.classCounts('items'), [revision]);
  const usedClasses = useLastPage(usedClassesState);
  const options: BrowseOptions = {
    ...(optionsState.status === 'ready' ? optionsState.data : NO_OPTIONS),
    usedClasses,
  };
  const itemsState = useAsync(() => api.listItems(query), [JSON.stringify(query), revision]);
  const shown: ApiPage<Item> | null = useLastPage(itemsState);
  // A bulk change can move items between types, so the counts follow the revision.
  const countsState = useAsync(() => placesApi.itemTypeCounts(), [revision]);
  const lastCounts = useLastPage(countsState);
  const chipCounts: ChipCounts =
    lastCounts !== null
      ? { status: 'ready', counts: lastCounts }
      : countsState.status === 'error'
        ? { status: 'failed' }
        : { status: 'loading' };
  // Unknown is not "none": a failed count keeps the class in view rather than hide what items carry.
  const showClass = chipCounts.status === 'ready' ? chipCounts.counts.withClass > 0 : chipCounts.status === 'failed';

  const active = activeFilters(state.filters);
  const filtered = active.length > 0;
  const setId = chosenId(state.filters.itemSetId);
  const place = useSetPlace(setId, revision);
  const setHasIdentifier = useSetHasIdentifier(setId, propertyOf(options, IDENTIFIER), revision);
  const links = state.filters.links;
  const linksPlace = useLinksPlace(links, revision);
  const filterWords = useFilterWords(state.filters, options, linksPlace);
  /** Filters besides the set narrow the set's items. */
  const narrowed = active.some((key) => key !== 'itemSetId');
  /** Filters besides the links filter narrow the linking items. */
  const linksNarrowed = active.some((key) => key !== 'links');
  const emptiness: Emptiness = setId !== null && !narrowed ? 'set' : filtered ? 'filtered' : 'none';
  // A set or a record the caller may not see: its card says so once, and nothing lists under it.
  const hidden = place.status === 'unavailable' || linksPlace.status === 'unavailable';
  const onFilter = (change: Partial<BrowseFilters>): void => {
    apply(withFilters(state, change));
  };
  const onClearAll = (): void => {
    apply(withoutFilters(state));
    setDraft('');
  };
  const pageIds = shown?.items.map((item) => item.id) ?? [];
  /** A row's place in the whole list: the rows on the pages before the one shown, then its own. */
  const hrefOf = (item: Item): string => {
    const before = shown === null ? 0 : (shown.page - 1) * shown.perPage;
    return itemPageHref(item.id, { walk: { browse: state, at: before + pageIds.indexOf(item.id) + 1 }, edit: false });
  };
  const viewProps = {
    hrefOf,
    options,
    showClass,
    picked,
    onPick: (id: ItemId, on: boolean) => {
      setPicked((current) => (on ? [...current, id] : current.filter((entry) => entry !== id)));
    },
    onPickPage: (on: boolean) => {
      setPicked((current) => [...current.filter((id) => !pageIds.includes(id)), ...(on ? pageIds : [])]);
    },
    onFilter,
  };

  return (
    <section className="items-browse">
      <TrashedHere
        of="items"
        onRestored={() => {
          setRevision((current) => current + 1);
        }}
      />
      <SetCard place={place} matching={narrowed && shown !== null ? shown.total : null} />
      <LinksCard links={links} place={linksPlace} matching={linksNarrowed && shown !== null ? shown.total : null} />
      {may('create', 'items') ? (
        <p>
          <a href="#/items/new">{t('items.add')}</a>
        </p>
      ) : null}
      <FilterBar
        state={state}
        draft={draft}
        searchRef={searchRef}
        options={options}
        optionsReady={optionsState.status === 'ready'}
        chipCounts={chipCounts}
        onDraft={setDraft}
        onClearSearch={() => {
          apply(withFilters(state, { search: '' }));
          setDraft('');
        }}
        onFilter={onFilter}
        onSort={(sort) => {
          apply({ ...state, sort, page: 1 });
        }}
        onView={(view) => {
          rememberView(view);
          apply({ ...state, view });
        }}
        setHasIdentifier={setHasIdentifier}
      />
      {/* A refused list says it once; a refused option list alone still leaves the rows. */}
      {optionsState.status === 'error' && itemsState.status !== 'error' ? (
        <ErrorNotice error={optionsState.error} />
      ) : null}
      <FilterChips
        filters={state.filters}
        options={options}
        linksPlace={linksPlace}
        onRemove={(key) => {
          apply(withoutFilter(state, key));
        }}
        onClearAll={onClearAll}
      />
      <Suspense fallback={null}>
        <SavedListBar
          key={savedQuery(state)}
          state={state}
          suggestedName={filterWords.map((word) => word.label).join(' · ')}
          onOpen={(list) => {
            apply({ ...state, list });
          }}
        />
      </Suspense>
      {hidden ? null : <BulkSiteActions picked={picked} />}
      {shown === null || hidden ? null : (
        <BulkEditBar
          picked={picked}
          query={query}
          total={shown.total}
          filtered={filtered}
          options={options}
          onChanged={() => {
            setRevision((current) => current + 1);
          }}
        />
      )}
      {shown === null || hidden ? null : <CsvDownload state={state} total={shown.total} picked={picked} />}
      {hidden ? null : itemsState.status === 'error' ? (
        <ErrorNotice error={itemsState.error} />
      ) : shown === null ? (
        <p role="status">{t('list.loading', { resource: t('resource.items') })}</p>
      ) : (
        <Results
          page={shown}
          busy={itemsState.status === 'loading'}
          view={state.view}
          showCount={filtered && setId === null && links === null}
          emptiness={emptiness}
          viewProps={viewProps}
          onClearAll={onClearAll}
          onPage={(page) => {
            apply({ ...state, page });
          }}
        />
      )}
    </section>
  );
};
