/**
 * The plain-words search: a description finds the standard term, ranked, and
 * a loose query does not return most of the vocabulary.
 */
import { describe, expect, it } from 'vitest';
import { plainName, searchTerms, type Termed } from '../src/app/plain-terms';
import { type Locale } from '../src/i18n';
import { termText } from '../src/i18n/termComments';

const entry = (term: string, label: string, comment: string | null = null): Termed => ({
  term,
  localName: term.split(':')[1] ?? term,
  label,
  comment,
});

/** A slice of the default install's properties, with their stored comments. */
const PROPERTIES: readonly Termed[] = [
  entry('dcterms:title', 'Title', 'A name given to the resource.'),
  entry('dcterms:creator', 'Creator', 'An entity responsible for making the resource.'),
  entry(
    'dcterms:contributor',
    'Contributor',
    'An entity responsible for making contributions to the resource.',
  ),
  entry(
    'dcterms:publisher',
    'Publisher',
    'An entity responsible for making the resource available.',
  ),
  entry(
    'dcterms:date',
    'Date',
    'A point or period of time associated with an event in the lifecycle of the resource.',
  ),
  entry('dcterms:created', 'Date Created', 'Date of creation of the resource.'),
  entry('dcterms:extent', 'Extent', 'The size or duration of the resource.'),
  entry('dcterms:subject', 'Subject', 'The topic of the resource.'),
  entry('dcterms:rights', 'Rights', 'Information about rights held in and over the resource.'),
  entry(
    'dcterms:provenance',
    'Provenance',
    'A statement of any changes in ownership and custody of the resource.',
  ),
  entry('bibo:numPages', 'number of pages', 'The number of pages contained in a document'),
  entry('bibo:pages', 'pages', 'A string of non-contiguous page spans'),
  entry('bibo:recipient', 'recipient', 'An agent that receives a communication document.'),
  entry('foaf:name', 'name', 'A name for some thing.'),
  entry('local:condition', 'Condition', null),
];

const terms = (query: string, locale: Locale = 'en') =>
  searchTerms(PROPERTIES, query, termText(locale)).map((found) => found.term);

describe('plain-words search', () => {
  it.each([
    ['who wrote it', 'en', 1, ['dcterms:creator']],
    ['photographer', 'en', Infinity, ['dcterms:creator']],
    // The page count ranks before the size, and what only shares a weak word is cut.
    ['how many pages', 'en', Infinity, ['bibo:numPages', 'dcterms:extent', 'bibo:pages']],
  ] as const)('finds terms for “%s” in %s', (query, locale, first, found) => {
    expect(terms(query, locale).slice(0, first), query).toEqual(found);
  });

  it('matches a term or a label exactly before anything else', () => {
    expect(terms('dcterms:date')[0]).toBe('dcterms:date');
    expect(terms('Title')[0]).toBe('dcterms:title');
  });

  it('finds a term the table does not know from its label', () => {
    expect(terms('condition')).toEqual(['local:condition']);
  });

  it('reads Spanish words in the Spanish locale', () => {
    expect(terms('quién escribió', 'es')[0]).toBe('dcterms:creator');
  });

  it('reads English plain words in a locale they are not curated in', () => {
    expect(terms('who wrote it', 'hi')[0]).toBe('dcterms:creator');
    expect(plainName(entry('dcterms:provenance', 'Provenance'), termText('hi'))).toBe('Where it came from');
  });

  it('finds nothing for an empty or unrelated query', () => {
    expect(terms('   ')).toEqual([]);
    expect(terms('zebra')).toEqual([]);
  });

  it('names a common term in plain words and any other by its label', () => {
    expect(plainName(entry('dcterms:provenance', 'Provenance'), termText('en'))).toBe('Where it came from');
    expect(plainName(entry('dcterms:provenance', 'Provenance'), termText('es'))).toBe('Procedencia');
    expect(plainName(entry('local:condition', 'Condition'), termText('en'))).toBe('Condition');
  });
});

describe('plain-words search over a few properties', () => {
  const FEW: readonly Termed[] = [
    entry('dcterms:title', 'Title', 'A name given to the resource.'),
    entry('dcterms:creator', 'Creator'),
    entry('dcterms:description', 'Description'),
    entry('dcterms:date', 'Date'),
    entry('dcterms:relation', 'Relation'),
    entry('bibo:annotates', 'annotates'),
  ];

  it.each([
    ['who wrote it', 1, ['dcterms:creator']],
    // The start of a label, a prefix or a term is enough.
    ['creat', Infinity, ['dcterms:creator']],
    ['BIBO:', Infinity, ['bibo:annotates']],
    ['Annot', Infinity, ['bibo:annotates']],
    ['  ', Infinity, []],
    ['zebra', Infinity, []],
  ] as const)('answers “%s”', (query, first, found) => {
    const answered = searchTerms(FEW, query, termText('en')).map((match) => match.term);
    expect(answered.slice(0, first), query).toEqual(found);
  });
});
