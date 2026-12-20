import { validIri, validLang, type AxiomJson } from '$lib/ontology';

function checked(iri: string) {
  if (!validIri(iri.trim())) throw new Error('Enter an absolute IRI for each name.');
  return iri.trim();
}
const list = (s: string) => s.split(/\s+/).filter(Boolean).map(checked);
export function structuredAxiom(
  kind: string,
  entity: string,
  fields: {
    properties: string;
    dataProperties: string;
    property: string;
    value: string;
    literal: boolean;
    negative: boolean;
    lang: string;
    datatype: string;
  },
): AxiomJson {
  const { properties, dataProperties, property, value, literal, negative } = fields;
  if (kind === 'Class') {
    const object = list(properties),
      data = list(dataProperties);
    if (!object.length && !data.length) throw new Error('A key needs at least one property.');
    return { type: 'HasKey', class: entity, objectProperties: object, dataProperties: data };
  }
  if (kind === 'ObjectProperty') {
    const chain = list(properties);
    if (chain.length < 2) throw new Error('A chain needs at least two properties.');
    return { type: 'SubObjectPropertyOf', chain, superProperty: entity };
  }
  const type = (negative ? 'Negative' : '') + (literal ? 'Data' : 'Object') + 'PropertyAssertion';
  const base = { type, source: entity, property: checked(property) };
  if (!literal) return { ...base, target: checked(value) };
  const lang = fields.lang.trim(),
    datatype = fields.datatype.trim();
  if (!validLang(lang) || (lang && datatype))
    throw new Error('Use a valid language tag or a datatype IRI.');
  return {
    ...base,
    value: {
      '@value': value,
      ...(lang ? { '@language': lang } : datatype ? { '@type': checked(datatype) } : {}),
    },
  };
}
