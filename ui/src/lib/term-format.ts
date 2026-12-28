// How a term reads for a person: numbers with digit groups, dates in words, plain text for
// strings. Nothing here changes a value. Each result carries the exact RDF syntax as its
// title, and a lexical form that its datatype does not allow is shown as it was written.
import type { Term } from './api';
import { abbreviateVector, isVectorLiteral, shorten, toSparql, XSD_STRING } from './rdf';
import type { PrefixMap } from './rdf';
import { isNumeric, RDF_LANG_STRING, validLexical, xsdLocal } from './xsd';

export type Literal = Extract<Term, { type: 'literal' }>;

export type HumanLiteral = {
  kind: 'text' | 'number' | 'time' | 'boolean' | 'vector' | 'typed' | 'malformed';
  text: string;
  /** The exact RDF syntax, cut when it is very long. */
  title: string;
  /** The datatype as a prefixed name, for the kinds whose text does not imply it. */
  datatype?: string;
  lang?: string;
  dir?: 'ltr' | 'rtl';
};

/** The longest IRI that is shown whole when it has no label and no prefix. */
export const IRI_MAX = 60;
const TITLE_MAX = 600;

/** Cut the middle of a long text, keeping its start and the end that tells IRIs apart. */
export function truncateMiddle(text: string, max = IRI_MAX): string {
  const chars = [...text];
  if (chars.length <= max || max < 3) return text;
  const head = Math.ceil((max - 1) * 0.45);
  return `${chars.slice(0, head).join('')}…${chars.slice(chars.length - (max - 1 - head)).join('')}`;
}

/** The RDF syntax of a term for a tooltip. */
export function rawTitle(term: Term): string {
  const raw = toSparql(term);
  return raw.length > TITLE_MAX ? `${raw.slice(0, TITLE_MAX)}…` : raw;
}

/**
 * Digit groups for a plain decimal numeral. Every digit stays, so large integers keep their
 * precision. Four digits are left alone because years and codes are common integers, and so
 * is a numeral with leading zeros.
 */
function group(numeral: string): string {
  const m = /^([+-]?)(\d+)(\.\d*)?$/.exec(numeral);
  if (!m || m[2].length < 5 || m[2].startsWith('0')) return numeral;
  return `${m[1]}${m[2].replace(/\B(?=(\d{3})+$)/g, ',')}${m[3] ?? ''}`;
}

const SUPERSCRIPT = '⁰¹²³⁴⁵⁶⁷⁸⁹';
const superscript = (n: string) =>
  n.replace(/^\+/, '').replace(/[-\d]/g, (c) => (c === '-' ? '⁻' : SUPERSCRIPT[Number(c)]));

/** A valid numeric lexical form for reading. */
export function humanNumber(value: string): string {
  if (/^[+]?INF$/.test(value)) return '∞';
  if (value === '-INF') return '-∞';
  if (!/[eE]/.test(value)) return group(value);
  const n = Number(value);
  // an exponent past the range of a double keeps its own digits
  if (!Number.isFinite(n) || (n === 0 && /[1-9]/.test(value.split(/[eE]/)[0]))) return value;
  const [mantissa, exponent] = String(n).split('e');
  return exponent ? `${mantissa} × 10${superscript(exponent)}` : group(mantissa);
}

const MONTHS = 'Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec'.split(' ');
const zone = (tz: string | undefined) =>
  !tz ? '' : /^(Z|[+-]00:00)$/.test(tz) ? ' UTC' : ` UTC${tz}`;

/** The clock of an XSD time: no seconds when they are zero, and at most milliseconds. */
function clock(hm: string, seconds: string): string {
  const [s, fraction = ''] = seconds.split('.');
  const ms = fraction.slice(0, 3).replace(/0+$/, '');
  return s === '00' && !ms ? hm : `${hm}:${s}${ms ? `.${ms}` : ''}`;
}

/** A date, date-time or time in words, in the time zone it was written in. */
export function humanTime(value: string, local: string): string | null {
  const m =
    /^(?:(-?\d{4,})-(\d\d)-(\d\d))?T?(?:(\d\d:\d\d):(\d\d(?:\.\d+)?))?(Z|[+-]\d\d:\d\d)?$/.exec(
      value,
    );
  if (!m || !validLexical(value, `http://www.w3.org/2001/XMLSchema#${local}`)) return null;
  const date = m[1] ? `${MONTHS[Number(m[2]) - 1]} ${Number(m[3])}, ${m[1]}` : '';
  const time = m[4] ? clock(m[4], m[5]) : '';
  return `${[date, time].filter(Boolean).join(', ')}${zone(m[6])}`;
}

const DURATION =
  /^(-)?P(?:(\d+)Y)?(?:(\d+)M)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+(?:\.\d+)?)S)?)?$/;

/** A duration in words, such as `1 day 2 h`, or null when it is malformed. */
export function humanDuration(value: string, local = 'duration'): string | null {
  const m = DURATION.exec(value);
  if (!m || /[PT]$/.test(value)) return null;
  const [, sign, y, mo, d, h, min, s] = m;
  if (local === 'dayTimeDuration' && (y || mo)) return null;
  if (local === 'yearMonthDuration' && (d || h || min || s)) return null;
  const word = (n: string | undefined, one: string) =>
    n && Number(n) ? `${group(n)} ${one}${Number(n) === 1 ? '' : 's'}` : '';
  const unit = (n: string | undefined, u: string) => (n && Number(n) ? `${group(n)} ${u}` : '');
  const parts = [
    word(y, 'year'),
    word(mo, 'month'),
    word(d, 'day'),
    unit(h, 'h'),
    unit(min, 'min'),
    unit(s, 's'),
  ].filter(Boolean);
  if (!parts.length) return local === 'yearMonthDuration' ? '0 months' : '0 s';
  return `${sign ? 'minus ' : ''}${parts.join(' ')}`;
}

const TIMES = new Set(['dateTime', 'dateTimeStamp', 'date', 'time']);
const DURATIONS = new Set(['duration', 'dayTimeDuration', 'yearMonthDuration']);

/** The reading of a literal. Never throws, whatever its lexical form is. */
export function humanLiteral(t: Literal, prefixes: PrefixMap): HumanLiteral {
  const title = rawTitle(t);
  // the compact syntax of recall results keeps the direction in the tag, `en--ltr`
  const [lang, tagged] = (t['xml:lang'] ?? '').split('--');
  const dir = t['its:dir'] ?? (tagged === 'ltr' || tagged === 'rtl' ? tagged : undefined);
  if (lang) return { kind: 'text', text: t.value, title, lang, dir };
  const dt = t.datatype;
  if (!dt || dt === XSD_STRING || dt === RDF_LANG_STRING)
    return { kind: 'text', text: t.value, title };
  if (isVectorLiteral(t))
    return { kind: 'vector', text: abbreviateVector(t.value, 3, t.datatype), title };

  const datatype = shorten(dt, prefixes) ?? dt;
  const malformed: HumanLiteral = {
    kind: 'malformed',
    text: t.value,
    title: `${title} is not a valid ${datatype}`,
    datatype,
  };
  const local = xsdLocal(dt);
  if (isNumeric(dt))
    return validLexical(t.value, dt)
      ? { kind: 'number', text: humanNumber(t.value), title }
      : malformed;
  if (local === 'boolean') {
    if (!validLexical(t.value, dt)) return malformed;
    return { kind: 'boolean', text: /^(true|1)$/.test(t.value) ? 'true' : 'false', title };
  }
  if (local && (TIMES.has(local) || DURATIONS.has(local))) {
    const text = TIMES.has(local) ? humanTime(t.value, local) : humanDuration(t.value, local);
    return text === null ? malformed : { kind: 'time', text, title };
  }
  return { kind: 'typed', text: t.value, title, datatype };
}

/** Whether a term reads as a number, which tables align to the right. */
export const isNumber = (t: Term | null | undefined): boolean =>
  t?.type === 'literal' && isNumeric(t.datatype) && validLexical(t.value, t.datatype!);

/** The text `TermView` shows for a term, with its suffixes, to size a table column. */
export function termText(
  t: Term | null | undefined,
  prefixes: PrefixMap,
  entity: (iri: string) => string,
  raw: boolean,
): string {
  if (!t) return '—';
  if (raw) return toSparql(t);
  switch (t.type) {
    case 'uri':
      return entity(t.value);
    case 'bnode':
      return `_:${t.value}`;
    case 'triple': {
      const { subject, predicate, object } = t.value;
      return `«${[subject, predicate, object].map((x) => termText(x, prefixes, entity, raw)).join(' ')}»`;
    }
    case 'literal': {
      const h = humanLiteral(t, prefixes);
      const suffix = h.lang ? `${h.lang}${h.dir ? `--${h.dir}` : ''}` : h.datatype;
      return `${h.text || 'empty text'}${suffix ? ` ${suffix}` : ''}`;
    }
  }
}
