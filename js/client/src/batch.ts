import { InvalidInputError, UnsupportedError } from '@sparkles-rdf/common';

const trivia = /(?:[ \t\r\n]+|#[^\r\n]*)*/y;
const iri = /<(?:[^<>"{}|^`\\\u0000-\u0020]|\\u[\da-fA-F]{4}|\\U[\da-fA-F]{8})*>/y;
const word = /[a-z]+(?![\w:\u0080-\uFFFF-])/iy;
const base =
  'A-Za-z\\u00C0-\\u00D6\\u00D8-\\u00F6\\u00F8-\\u02FF\\u0370-\\u037D\\u037F-\\u1FFF\\u200C-\\u200D\\u2070-\\u218F\\u2C00-\\u2FEF\\u3001-\\uD7FF\\uF900-\\uFDCF\\uFDF0-\\uFFFD\\u{10000}-\\u{EFFFF}';
const prefixName = new RegExp(
  `^[${base}](?:[${base}_0-9\\-\\u00b7\\u0300-\\u036f\\u203f\\u2040.]*[${base}_0-9\\-\\u00b7\\u0300-\\u036f\\u203f\\u2040])?$`,
  'u',
);
export function validPrefix(label: string): boolean {
  return label === '' || prefixName.test(label);
}
const prefix = /[^\s:#<>]*:/y;
const escapedLocal = /\\[_~.\-!$&'()*+,;=/?#@%]/y;
const operations = new Set([
  'LOAD',
  'CLEAR',
  'DROP',
  'ADD',
  'MOVE',
  'COPY',
  'CREATE',
  'INSERT',
  'DELETE',
  'WITH',
]);

function matchAt(pattern: RegExp, text: string, at: number): string | undefined {
  pattern.lastIndex = at;
  return pattern.exec(text)?.[0];
}

function afterTrivia(text: string, at: number): number {
  return at + matchAt(trivia, text, at)!.length;
}

function afterString(text: string, at: number, invalid: (message: string) => never): number {
  const quote = text[at];
  const delimiter = text.startsWith(quote.repeat(3), at) ? quote.repeat(3) : quote;
  for (let i = at + delimiter.length; i < text.length; i++) {
    if (text.startsWith(delimiter, i)) return i + delimiter.length;
    if (text[i] === '\\') i++;
    else if (delimiter.length === 1 && (text[i] === '\r' || text[i] === '\n')) break;
  }
  return invalid('unterminated string');
}

/** Return an unexpected or missing separator after a complete lexical pass. */
function mismatchedSeparator(
  text: string,
  index: number,
  allowPrologue: boolean,
  expected: readonly number[] = [],
): number | undefined {
  const invalid = (message: string): never => {
    throw new InvalidInputError(`Batch statement ${index + 1}: ${message}`, {
      statement: index + 1,
    });
  };
  if (typeof text !== 'string') return invalid('expected SPARQL text');
  let at = afterTrivia(text, 0);
  let keyword = matchAt(word, text, at)?.toUpperCase();
  while (keyword === 'PREFIX' || keyword === 'BASE' || keyword === 'VERSION') {
    if (!allowPrologue)
      throw new UnsupportedError(
        `Batch statement ${index + 1}: Sparkles requires declarations at the start of the request; use batch options or the first statement`,
        { statement: index + 1 },
      );
    at = afterTrivia(text, at + keyword.length);
    if (keyword === 'PREFIX') {
      const label = matchAt(prefix, text, at) ?? invalid('expected a prefix label');
      if (!validPrefix(label.slice(0, -1))) invalid('invalid prefix label');
      at = afterTrivia(text, at + label.length);
    }
    if (keyword === 'VERSION') {
      if (text[at] !== '"' && text[at] !== "'") invalid('expected a version string');
      at = afterString(text, at, invalid);
    } else {
      const declaration = matchAt(iri, text, at) ?? invalid('expected a declaration IRI');
      at += declaration.length;
    }
    at = afterTrivia(text, at);
    keyword = matchAt(word, text, at)?.toUpperCase();
  }
  if (!keyword || !operations.has(keyword)) invalid('expected one SPARQL Update operation');

  const closing: string[] = [];
  let separator: number | undefined;
  let seen = 0;
  for (; at < text.length; at++) {
    const c = text[at];
    if (c === '#' || c === ' ' || c === '\t' || c === '\r' || c === '\n') {
      at = afterTrivia(text, at) - 1;
    } else if (c === '"' || c === "'") {
      at = afterString(text, at, invalid) - 1;
    } else if (c === '<') {
      // An unmatched '<' may be a comparison operator or part of a triple term.
      const name = matchAt(iri, text, at);
      if (name !== undefined) at += name.length - 1;
    } else if (c === '\\') {
      if (matchAt(escapedLocal, text, at) !== undefined) at++;
    } else if (c === '{' || c === '(' || c === '[') {
      closing.push(c === '{' ? '}' : c === '(' ? ')' : ']');
    } else if (c === '}' || c === ')' || c === ']') {
      if (closing.pop() !== c) invalid('unmatched closing delimiter');
    } else if (c === ';' && closing.length === 0) {
      if (at !== expected[seen]) separator ??= at;
      seen++;
    }
  }
  if (closing.length !== 0) invalid('unclosed delimiter');
  return separator ?? expected[seen];
}

const statementJoin = '\n;\n';

function hasExpandedMismatch(text: string, index: number, expected?: readonly number[]): boolean {
  try {
    return mismatchedSeparator(text, index, true, expected) !== undefined;
  } catch (error) {
    // A contextual escape can make the alternate dialect's entire request invalid.
    if (!(error instanceof InvalidInputError)) throw error;
    return false;
  }
}

function checkExpandedBoundaries(statements: readonly string[]): void {
  // Some endpoints expand Unicode escapes before tokenizing SPARQL.
  const expanded = statements.map((part, index) => {
    const text = part.replace(/\\(?:u([\da-fA-F]{4})|U([\da-fA-F]{8}))/g, (escape, short, long) => {
      const point = parseInt(short ?? long, 16);
      return point <= 0x10ffff && (point < 0xd800 || point > 0xdfff)
        ? String.fromCodePoint(point)
        : escape;
    });
    if (text !== part && hasExpandedMismatch(text, index))
      throw new InvalidInputError(
        `Batch statement ${index + 1}: a Unicode escape introduces an update separator`,
        { statement: index + 1 },
      );
    return text;
  });
  if (expanded.length < 2 || expanded.every((text, index) => text === statements[index])) return;

  // A string that looks unterminated in one entry can close in the next entry.
  const boundaries: number[] = [];
  let offset = 0;
  for (let index = 0; index < expanded.length - 1; index++) {
    offset += expanded[index].length;
    boundaries.push(offset + 1); // the semicolon follows the join's first newline
    offset += statementJoin.length;
  }
  if (hasExpandedMismatch(expanded.join(statementJoin), 0, boundaries))
    throw new InvalidInputError('A Unicode escape changes the update boundaries of the batch');
}

export function batchText(updates: readonly string[], sparkles: boolean): string {
  if (updates.length === 0) throw new InvalidInputError('A batch needs at least one update');
  const statements = Array.from(updates, (text, i) => {
    const separator = mismatchedSeparator(text, i, i === 0 || !sparkles);
    if (separator !== undefined && afterTrivia(text, separator + 1) !== text.length)
      throw new InvalidInputError(`Batch statement ${i + 1}: expected one update per entry`, {
        statement: i + 1,
      });
    return separator === undefined ? text : text.slice(0, separator) + text.slice(separator + 1);
  });
  if (!sparkles) checkExpandedBoundaries(statements);
  // Put each separator on a new line so an entry's trailing comment cannot consume it.
  return statements.join(statementJoin);
}
