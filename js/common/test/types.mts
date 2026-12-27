// Compiled by types.test.mjs and never run. An `@ts-expect-error` whose line compiles is
// an error too, so these lines also check that the types refuse what the factory does.
import type * as RDF from '@rdfjs/types';
import { factory, type DataFactory, type Literal } from '@sparkles-rdf/common';

type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
const is = <_T extends true>() => {};

declare const quad: RDF.Quad;
declare const term: RDF.Term;
declare const maybeQuad: RDF.Quad | undefined;
declare const maybeTerm: RDF.Term | null;

const empty: RDF.Literal = factory.literal();
const tagged: RDF.Literal = factory.literal('a', 'en');
const directional = factory.literal('a', { language: 'en', direction: 'ltr' });
const typed = factory.literal('1', factory.namedNode('urn:datatype'));
// @ts-expect-error A value that is given is a string.
factory.literal(undefined);
// @ts-expect-error A value that is given is a string.
factory.literal(1);

const noTerm = factory.fromTerm(null);
is<Equal<typeof noTerm, null>>();
const missingTerm = factory.fromTerm(undefined);
is<Equal<typeof missingTerm, null>>();
const copiedTerm = factory.fromTerm(maybeTerm);
is<Equal<typeof copiedTerm, RDF.Term | null>>();
const node: RDF.NamedNode = factory.fromTerm(factory.namedNode('urn:a'));
const someTerm: RDF.Term = factory.fromTerm(term);

const noQuad = factory.fromQuad(null);
is<Equal<typeof noQuad, null>>();
const missingQuad = factory.fromQuad(undefined);
is<Equal<typeof missingQuad, null>>();
const copiedQuad = factory.fromQuad(maybeQuad);
is<Equal<typeof copiedQuad, RDF.Quad | null>>();
const someQuad: RDF.Quad = factory.fromQuad(quad);

const native: Literal = factory.fromJs(1n);
const named: DataFactory = factory;
const standard: RDF.DataFactory = factory;
void [empty, tagged, directional, typed, node, someTerm, someQuad, native, named, standard];
