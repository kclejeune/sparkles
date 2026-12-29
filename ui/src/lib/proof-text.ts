// Facts of an inference proof in words, in Manchester syntax and as raw RDF. No Svelte here.

import type { Term } from './api';
import { predicateWords } from './memory';
import {
  displayIri,
  localName,
  RDF_TYPE,
  shorten,
  toSparql,
  WELL_KNOWN,
  type PrefixMap,
} from './rdf';
import { humanLiteral } from './term-format';
import { tripleKey, walk, type Derivation, type WhyTriple } from './why';

export type ProofSyntax = 'plain' | 'manchester' | 'raw';
export const SYNTAXES: { value: ProofSyntax; label: string }[] = [
  { value: 'plain', label: 'Plain' },
  { value: 'manchester', label: 'Manchester' },
  { value: 'raw', label: 'Raw RDF' },
];

/** A piece of a written fact: text, or a term with the text that stands for it. */
export type Part = string | { term: Term; text: string };

/** How an entity is written in a sentence. */
export type Namer = (iri: string) => string;

const { rdfs: RDFS, owl: OWL } = WELL_KNOWN;

function irisOf(t: Term, out: Set<string>) {
  if (t.type === 'uri') out.add(t.value);
  else if (t.type === 'triple')
    for (const x of [t.value.subject, t.value.predicate, t.value.object]) irisOf(x, out);
}

/**
 * Local names for the entities of `triples`. Two entities that share a local name keep
 * their prefixed names, so a sentence never makes two things look like one.
 */
export function namer(triples: readonly WhyTriple[], prefixes: PrefixMap): Namer {
  const iris = new Set<string>();
  for (const t of triples) for (const x of [t.s, t.p, t.o]) irisOf(x, iris);
  const used = new Map<string, number>();
  for (const iri of iris) used.set(localName(iri), (used.get(localName(iri)) ?? 0) + 1);
  return (iri) => {
    const local = localName(iri);
    return local && (used.get(local) ?? 0) < 2 ? local : displayIri(iri, prefixes);
  };
}

/** The names of a whole proof, so that its conclusion and its facts are written alike. */
export const proofNamer = (tree: Derivation, prefixes: PrefixMap): Namer =>
  namer(
    walk(tree).flatMap((d) => (d.relation ? [] : [d.triple])),
    prefixes,
  );

const CHARACTERISTICS: Record<string, [words: string, manchester: string]> = {
  TransitiveProperty: ['transitive', 'Transitive'],
  SymmetricProperty: ['symmetric', 'Symmetric'],
  AsymmetricProperty: ['asymmetric', 'Asymmetric'],
  FunctionalProperty: ['functional', 'Functional'],
  InverseFunctionalProperty: ['inverse functional', 'InverseFunctional'],
  ReflexiveProperty: ['reflexive', 'Reflexive'],
  IrreflexiveProperty: ['irreflexive', 'Irreflexive'],
};

function characteristic(t: WhyTriple) {
  if (t.p.type !== 'uri' || t.p.value !== RDF_TYPE) return undefined;
  if (t.o.type !== 'uri' || !t.o.value.startsWith(OWL)) return undefined;
  const local = t.o.value.slice(OWL.length);
  // a name such as `constructor` is no entry of the table
  return Object.hasOwn(CHARACTERISTICS, local) ? CHARACTERISTICS[local] : undefined;
}

/** A fact as a sentence without its full stop: `every Cat is an Animal`. */
export function plainParts(t: WhyTriple, name: Namer, prefixes: PrefixMap): Part[] {
  const part = (term: Term): Part => ({
    term,
    text: term.type === 'uri' ? name(term.value) : term.type === 'bnode' ? `_:${term.value}` : '',
  });
  const s = part(t.s);
  const o = part(t.o);
  const kind = characteristic(t);
  if (kind) return [s, ` is ${kind[0]}`];
  const article = typeof o !== 'string' && /^[aeio]/i.test(o.text) ? 'an' : 'a';
  // an anonymous class has no name to count with
  const named = t.o.type === 'uri';
  const member = named ? ` ${article} ` : ' in the class ';
  const p = t.p.type === 'uri' ? t.p.value : '';
  switch (p) {
    case RDF_TYPE:
      return [s, ` is${member}`, o];
    case RDFS + 'subClassOf':
      return t.s.type === 'uri'
        ? ['every ', s, ` is${member}`, o]
        : ['every member of ', s, ` is${member}`, o];
    case RDFS + 'subPropertyOf':
      return [s, ' implies ', o];
    case RDFS + 'domain':
      return ['whatever has the property ', s, ` is${member}`, o];
    case RDFS + 'range':
      return ['every value of the property ', s, ` is${member}`, o];
    case OWL + 'inverseOf':
      return [s, ' is the inverse of ', o];
    case OWL + 'equivalentClass':
      return [s, ' and ', o, ' are the same class'];
    case OWL + 'equivalentProperty':
      return [s, ' and ', o, ' are the same property'];
    case OWL + 'disjointWith':
      return ['nothing is in both ', s, ' and ', o];
    case OWL + 'sameAs':
      return [s, ' is the same as ', o];
    case OWL + 'differentFrom':
      return [s, ' is different from ', o];
    default:
      return [
        s,
        ' ',
        t.p.type === 'uri' ? { term: t.p, text: predicateWords(p, prefixes) } : part(t.p),
        ' ',
        o,
      ];
  }
}

/**
 * A fact as an axiom in the Manchester syntax that ontology editors show. A triple that is
 * no axiom of its own, such as a cell of a list, is written as subject, property and value.
 */
export function manchesterParts(t: WhyTriple, prefixes: PrefixMap): Part[] {
  const part = (term: Term): Part => ({
    term,
    text: term.type === 'uri' ? (shorten(term.value, prefixes) ?? `<${term.value}>`) : syntax(term),
  });
  const syntax = (term: Term): string => {
    if (term.type === 'literal' && term.datatype) {
      const datatype = shorten(term.datatype, { ...WELL_KNOWN, ...prefixes });
      if (datatype) return `${JSON.stringify(term.value)}^^${datatype}`;
    }
    return toSparql(term);
  };
  const s = part(t.s);
  const o = part(t.o);
  const kind = characteristic(t);
  if (kind) return [`${kind[1]}: `, s];
  const p = t.p.type === 'uri' ? t.p.value : '';
  const keyword: Record<string, string> = {
    [RDF_TYPE]: 'Type',
    [RDFS + 'subClassOf']: 'SubClassOf',
    [RDFS + 'subPropertyOf']: 'SubPropertyOf',
    [RDFS + 'domain']: 'Domain',
    [RDFS + 'range']: 'Range',
    [OWL + 'inverseOf']: 'InverseOf',
    [OWL + 'equivalentClass']: 'EquivalentTo',
    [OWL + 'equivalentProperty']: 'EquivalentTo',
    [OWL + 'disjointWith']: 'DisjointWith',
    [OWL + 'sameAs']: 'SameAs',
    [OWL + 'differentFrom']: 'DifferentFrom',
  };
  return Object.hasOwn(keyword, p) ? [s, ` ${keyword[p]} `, o] : [s, ' ', part(t.p), ' ', o];
}

/** The exact triple, with full IRIs and datatypes. */
export const rawParts = (t: WhyTriple): Part[] => [
  { term: t.s, text: toSparql(t.s) },
  ' ',
  { term: t.p, text: toSparql(t.p) },
  ' ',
  { term: t.o, text: toSparql(t.o) },
];

/** The statement as Turtle, inside its named graph when it has one. */
export function statement(t: WhyTriple, graph?: string): string {
  const triple = `${toSparql(t.s)} ${toSparql(t.p)} ${toSparql(t.o)} .`;
  return graph && graph !== 'default' ? `GRAPH <${graph}> {\n  ${triple}\n}` : triple;
}

const textOf = (parts: Part[]) =>
  parts
    .map((p) =>
      typeof p === 'string'
        ? p
        : p.text || (p.term.type === 'literal' ? humanLiteral(p.term, {}).text : toSparql(p.term)),
    )
    .join('');

/** The most reasons that a summary names before it counts the rest. */
const REASONS = 3;

/**
 * One line for a whole proof: the conclusion and the facts it rests on, however many
 * rules lie between them.
 */
export function proofSummary(root: Derivation, name: Namer, prefixes: PrefixMap): string {
  const say = (d: Derivation) => {
    if (d.relation)
      return `${d.relation.name}(${d.relation.args
        .map((a) => (a.type === 'uri' ? name(a.value) : toSparql(a)))
        .join(', ')})`;
    return textOf(plainParts(d.triple, name, prefixes));
  };
  const head = say(root);
  if (root.kind === 'asserted') return `${head}, which is stated in the data.`;
  if (root.kind === 'axiom') return `${head}, which holds in every dataset under these rules.`;
  const seen = new Set<string>();
  const basis = walk(root)
    .slice(1)
    .filter((d) => {
      if (d.shared || !['asserted', 'ref', 'unexplained'].includes(d.kind)) return false;
      const key = d.relation ? say(d) : tripleKey(d.triple);
      return !seen.has(key) && !!seen.add(key);
    });
  if (!basis.length) return `${head}, by the rule ${root.rule?.name ?? 'of this program'}.`;
  const reasons = basis.slice(0, REASONS).map(say);
  const rest = basis.length - reasons.length;
  if (rest) reasons.push(`${rest} more fact${rest === 1 ? '' : 's'}`);
  const list =
    reasons.length === 1
      ? reasons[0]
      : `${reasons.slice(0, -1).join(', ')} and ${reasons[reasons.length - 1]}`;
  // a hypothesis proves nothing about the data as it is
  return basis.some((d) => d.missing) ? `If ${list}, then ${head}.` : `${head} because ${list}.`;
}
