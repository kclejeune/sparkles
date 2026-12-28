// The demo datasets the Datasets page loads in one step: a small RDF document, starter
// queries that return rows on it, and the page to look at next. They follow the worked
// examples of docs/learn/use-cases, so a reader can try a page without a terminal. Every name,
// place and figure is made up.

import type { TextConfig } from './api';

export type DemoPresetId = 'ops-demo' | 'docqa-demo' | 'bio-demo' | 'geo-demo';

export type StarterQuery = {
  title: string;
  /** What the rows show, in one sentence. */
  summary: string;
  query: string;
  /** The query reads the full-text index, which only a new dataset is sure to have. */
  needsText?: boolean;
};

/** A page of the web UI on the loaded dataset. */
export type DemoPage = {
  label: string;
  path: '/explore' | '/workbench/ontology';
  params: Record<string, string>;
};

export type DemoPreset = {
  id: DemoPresetId;
  title: string;
  summary: string;
  /** The payload's file name. Its extension tells the server the format. */
  file: string;
  mediaType: 'text/turtle' | 'application/trig';
  payload: string;
  /** Quads in the payload. */
  quads: number;
  /** The payload has blank nodes, which a second load adds again under new labels. */
  blankNodes: boolean;
  /** The full-text index a new dataset gets. */
  text?: TextConfig;
  /** The first query is the one to open first. */
  queries: [StarterQuery, ...StarterQuery[]];
  /** Things to try, in order. */
  tour: string[];
  next: DemoPage;
};

const OPS: DemoPreset = {
  id: 'ops-demo',
  title: 'Service operations and agent memory',
  summary:
    'A service catalog, monitoring aliases in their own graphs, an OWL deployment policy, and an agent claim that a later ticket replaced.',
  file: 'ops-demo.trig',
  mediaType: 'application/trig',
  quads: 71,
  blankNodes: true,
  payload: `@prefix ops: <https://ops.example/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix prov: <http://www.w3.org/ns/prov#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix spk: <urn:x-sparkles:> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

# The service catalog
ops:checkout a ops:Service ;
  rdfs:label "Checkout" ;
  ops:owner ops:team-commerce ;
  ops:dependsOn ops:payments .

ops:payments a ops:Service ;
  rdfs:label "Payments" ;
  ops:owner ops:team-billing ;
  ops:dependsOn ops:lib-crypto-1 .

ops:billing a ops:RegulatedService ;
  rdfs:label "Billing" ;
  ops:owner ops:team-billing ;
  ops:dependsOn ops:payments ;
  ops:deployedIn ops:eu-central-1 .

ops:webhooks a ops:Service ;
  rdfs:label "Webhooks" ;
  ops:owner ops:team-platform ;
  ops:dependsOn ops:lib-crypto-alias .

ops:lib-crypto-alias ops:aliasOf ops:lib-crypto-1 .

ops:cve-2026-1042 a ops:Advisory ;
  rdfs:label "CVE-2026-1042" ;
  ops:severity "critical" ;
  ops:affects ops:lib-crypto-1 .

# The deployment policy: a regulated service runs only in approved regions
ops:Service a owl:Class ;
  rdfs:label "Service" .
ops:Region a owl:Class ;
  rdfs:label "Region" .
ops:ApprovedRegion a owl:Class ;
  rdfs:label "Approved region" ;
  rdfs:subClassOf ops:Region ;
  owl:disjointWith ops:RestrictedRegion .
ops:RestrictedRegion a owl:Class ;
  rdfs:label "Restricted region" ;
  rdfs:subClassOf ops:Region .
ops:RegulatedService a owl:Class ;
  rdfs:label "Regulated service" ;
  rdfs:subClassOf ops:Service , [
    a owl:Restriction ;
    owl:onProperty ops:deployedIn ;
    owl:allValuesFrom ops:ApprovedRegion
  ] .
ops:deployedIn a owl:ObjectProperty ;
  rdfs:label "deployed in" .
ops:primaryRegion a owl:DatatypeProperty , owl:FunctionalProperty ;
  rdfs:label "primary region" .
ops:eu-central-1 a ops:ApprovedRegion .
ops:us-east-1 a ops:RestrictedRegion .

# The names two monitoring tools use for the same services
GRAPH <urn:telemetry:metrics> {
  <urn:metrics:job/billing-api> ops:aliasOf ops:billing ;
    ops:errorRate 0.021 .
  <urn:metrics:job/checkout-web> ops:aliasOf ops:checkout ;
    ops:errorRate 0.004 .
}
GRAPH <urn:telemetry:traces> {
  <urn:traces:service/billing-svc> ops:aliasOf ops:billing ;
    ops:p95Millis 340 .
  <urn:traces:service/checkout> ops:aliasOf ops:checkout ;
    ops:p95Millis 120 .
}

# An agent read the runbook. The claim no longer holds, so only its record is left.
GRAPH <urn:doc:runbook-2026-01> {
  <urn:claim:billing-region-1> rdf:reifies <<( ops:billing ops:primaryRegion "us-east-1" )>> ;
    prov:wasDerivedFrom <urn:doc:runbook-2026-01> ;
    prov:wasGeneratedBy <urn:activity:read-runbook> ;
    prov:generatedAtTime "2026-01-12T09:00:00Z"^^xsd:dateTime ;
    prov:wasInvalidatedBy <urn:activity:read-ticket> ;
    prov:invalidatedAtTime "2026-04-03T15:30:00Z"^^xsd:dateTime ;
    spk:quote "Billing primary region: us-east-1" .
  <urn:activity:read-runbook> a prov:Activity .
}

# The migration ticket replaced it.
GRAPH <urn:ticket:ops-418> {
  ops:billing ops:primaryRegion "eu-central-1" .
  <urn:claim:billing-region-2> rdf:reifies <<( ops:billing ops:primaryRegion "eu-central-1" )>> ;
    prov:wasDerivedFrom <urn:ticket:ops-418> ;
    prov:wasGeneratedBy <urn:activity:read-ticket> ;
    prov:generatedAtTime "2026-04-03T15:30:00Z"^^xsd:dateTime ;
    prov:wasRevisionOf <urn:claim:billing-region-1> ;
    spk:quote "Migrated billing primary region to eu-central-1" .
  <urn:activity:read-ticket> a prov:Activity .
}
`,
  queries: [
    {
      title: 'Services exposed to the advisory',
      summary:
        'Follows dependencies and library aliases from each service to the affected library.',
      query: `PREFIX ops: <https://ops.example/>

SELECT ?service ?owner WHERE {
  ops:cve-2026-1042 ops:affects ?library .
  ?service (ops:dependsOn|ops:aliasOf)+ ?library ;
    ops:owner ?owner .
}
ORDER BY ?service`,
    },
    {
      title: 'What the agent claimed, and when it changed',
      summary: 'Lists each claim about the billing region with its source, quote and end time.',
      query: `PREFIX ops: <https://ops.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX spk: <urn:x-sparkles:>

SELECT ?region ?source ?quote ?invalidated WHERE {
  GRAPH ?g {
    ?claim rdf:reifies <<( ops:billing ops:primaryRegion ?region )>> ;
      prov:wasDerivedFrom ?source ;
      prov:generatedAtTime ?recorded ;
      spk:quote ?quote .
    OPTIONAL { ?claim prov:invalidatedAtTime ?invalidated }
  }
}
ORDER BY ?recorded`,
    },
    {
      title: 'One service under its monitoring names',
      summary: 'Joins the metrics and traces graphs to the catalog through their aliases.',
      query: `PREFIX ops: <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?service ?errorRate ?p95Millis WHERE {
  ?id a/rdfs:subClassOf* ops:Service ;
    rdfs:label ?service .
  GRAPH <urn:telemetry:metrics> { ?job ops:aliasOf ?id ; ops:errorRate ?errorRate }
  GRAPH <urn:telemetry:traces> { ?span ops:aliasOf ?id ; ops:p95Millis ?p95Millis }
}
ORDER BY DESC(?errorRate)`,
    },
    {
      title: 'Regulated services and their regions',
      summary: 'Checks where each regulated service runs against the approved regions.',
      query: `PREFIX ops: <https://ops.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?service ?region ?approved WHERE {
  ?service a ops:RegulatedService ;
    ops:deployedIn ?region .
  BIND(EXISTS { ?region a ops:ApprovedRegion } AS ?approved)
}`,
    },
  ],
  tour: [
    'Run the advisory query. Webhooks is exposed only through a library alias.',
    'Run the claims query to see the runbook claim beside the ticket that replaced it.',
    'Open the Memory tab of Billing for the quote behind its current region, and show superseded facts to see the old one.',
  ],
  next: {
    label: 'See what is known about Billing',
    path: '/explore',
    params: { iri: 'https://ops.example/billing', view: 'memory' },
  },
};

const DOCQA: DemoPreset = {
  id: 'docqa-demo',
  title: 'Document question answering',
  summary:
    'Public and internal documents in separate graphs, with claims that keep the passage they were taken from.',
  file: 'docqa-demo.trig',
  mediaType: 'application/trig',
  quads: 26,
  blankNodes: false,
  text: { predicates: ['urn:x-sparkles:quote'] },
  payload: `@prefix ex: <https://docs.example/> .
@prefix prov: <http://www.w3.org/ns/prov#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix spk: <urn:x-sparkles:> .

# The catalog names each document and its audience, and none of its claims
ex:service-search a ex:Service ;
  rdfs:label "Search" .
ex:q1-status-report a ex:Document ;
  rdfs:label "Q1 status report" ;
  ex:about ex:service-search ;
  ex:audience <urn:docs:public> .
ex:postmortem-2026-04 a ex:Document ;
  rdfs:label "April postmortem" ;
  ex:about ex:service-search ;
  ex:audience <urn:docs:internal> .

# What a customer may read
GRAPH <urn:docs:public> {
  ex:service-search ex:slaTarget "99.9%" .
  ex:claim-1 rdf:reifies <<( ex:service-search ex:slaTarget "99.9%" )>> ;
    prov:wasDerivedFrom ex:q1-status-report ;
    spk:quote "Search uptime target remains 99.9% for customer queries." .

  ex:service-search ex:status "recovered" .
  ex:claim-2 rdf:reifies <<( ex:service-search ex:status "recovered" )>> ;
    prov:wasDerivedFrom ex:q1-status-report ;
    spk:quote "Search recovered from the April slowdown within two hours." .
}

# What only staff may read
GRAPH <urn:docs:internal> {
  ex:service-search ex:rootCause "replica index lag during nightly compaction" .
  ex:claim-3 rdf:reifies <<( ex:service-search ex:rootCause "replica index lag during nightly compaction" )>> ;
    prov:wasDerivedFrom ex:postmortem-2026-04 ;
    spk:quote "Search latency spiked due to replica index lag during nightly compaction." .

  ex:service-search ex:followUp "alert on replica lag above 30 seconds" .
  ex:claim-4 rdf:reifies <<( ex:service-search ex:followUp "alert on replica lag above 30 seconds" )>> ;
    prov:wasDerivedFrom ex:postmortem-2026-04 ;
    spk:quote "The team will alert on replica lag above 30 seconds." .
}
`,
  queries: [
    {
      title: 'Every claim with its passage',
      summary: 'Shows each fact with its audience, its source document and the quoted passage.',
      query: `PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX spk: <urn:x-sparkles:>

SELECT ?audience ?source ?property ?value ?quote WHERE {
  GRAPH ?audience {
    ?claim rdf:reifies <<( ?subject ?property ?value )>> ;
      prov:wasDerivedFrom ?source ;
      spk:quote ?quote .
  }
}
ORDER BY ?audience ?claim`,
    },
    {
      title: 'What the public documents say',
      summary: 'Reads claims from the public graph alone, as an external reader would.',
      query: `PREFIX ex: <https://docs.example/>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX spk: <urn:x-sparkles:>

SELECT ?document ?property ?value ?quote WHERE {
  GRAPH <urn:docs:public> {
    ?claim rdf:reifies <<( ex:service-search ?property ?value )>> ;
      prov:wasDerivedFrom ?source ;
      spk:quote ?quote .
  }
  ?source rdfs:label ?document .
}
ORDER BY ?property`,
    },
    {
      title: 'Search the passages for "replica lag"',
      summary:
        'Ranks the quoted passages with full-text search and returns the claims behind them.',
      needsText: true,
      query: `PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX spk: <urn:x-sparkles:>
PREFIX text: <http://jena.apache.org/text#>

SELECT ?audience ?source ?value ?quote ?score WHERE {
  GRAPH ?audience {
    (?claim ?score) text:query (spk:quote "replica lag" 5) .
    ?claim rdf:reifies <<( ?subject ?property ?value )>> ;
      prov:wasDerivedFrom ?source ;
      spk:quote ?quote .
  }
}
ORDER BY DESC(?score)`,
    },
  ],
  tour: [
    'Run the first query and compare the public and internal rows.',
    'Run the public query. The root cause is missing because its document is internal.',
    'Open the Memory tab of the Search service to see each fact with its source and passage.',
  ],
  next: {
    label: 'See what is known about Search',
    path: '/explore',
    params: { iri: 'https://docs.example/service-search', view: 'memory' },
  },
};

const BIO: DemoPreset = {
  id: 'bio-demo',
  title: 'Biomedical ontology',
  summary:
    'A small OWL class hierarchy of heart disorders with a disjointness axiom, and a SHACL shape that finds classes without a label.',
  file: 'bio-demo.trig',
  mediaType: 'application/trig',
  quads: 60,
  blankNodes: true,
  payload: `@prefix : <https://bio.example/> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

<https://bio.example/cardio> a owl:Ontology ;
  rdfs:label "Cardiology demo ontology" .

# Location passes from a part to its whole
:partOf a owl:ObjectProperty , owl:TransitiveProperty ;
  rdfs:label "part of" .
:locatedIn a owl:ObjectProperty ;
  rdfs:label "located in" ;
  owl:propertyChainAxiom ( :locatedIn :partOf ) .

# Anatomy. Cell and Organ have no label, which the shape below reports.
:Cell a owl:Class ;
  owl:disjointWith :Organ .
:Organ a owl:Class .
:Heart a owl:Class ;
  rdfs:label "heart" ;
  rdfs:subClassOf :Organ .
:CardiacMuscleCell a owl:Class ;
  rdfs:label "cardiac muscle cell" ;
  rdfs:subClassOf :Cell , [
    a owl:Restriction ;
    owl:onProperty :partOf ;
    owl:someValuesFrom :Heart
  ] .

# Disorders. Nothing states that Myocarditis is a CardiacDisorder.
:Disorder a owl:Class ;
  rdfs:label "disorder" .
:CardiacDisorder a owl:Class ;
  rdfs:label "cardiac disorder" ;
  owl:equivalentClass [
    a owl:Class ;
    owl:intersectionOf (
      :Disorder
      [ a owl:Restriction ; owl:onProperty :locatedIn ; owl:someValuesFrom :Heart ]
    )
  ] .
:Myocarditis a owl:Class ;
  rdfs:label "myocarditis" ;
  rdfs:comment "Inflammation of the heart muscle." ;
  rdfs:subClassOf :Disorder , [
    a owl:Restriction ;
    owl:onProperty :locatedIn ;
    owl:someValuesFrom :CardiacMuscleCell
  ] .

# Every named class needs a label
GRAPH <https://bio.example/shapes> {
  :NamedClassLabelShape a sh:NodeShape ;
    sh:targetClass owl:Class ;
    sh:message "A named class needs an rdfs:label." ;
    sh:or (
      [ sh:nodeKind sh:BlankNode ]
      [ sh:property [ sh:path rdfs:label ; sh:minCount 1 ; sh:datatype xsd:string ] ]
    ) .
}
`,
  queries: [
    {
      title: 'The stated class hierarchy',
      summary: 'Lists each class with the parents the ontology states, before any reasoning.',
      query: `PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?class ?label ?parent WHERE {
  ?class a owl:Class .
  FILTER(isIRI(?class))
  OPTIONAL { ?class rdfs:label ?label }
  OPTIONAL { ?class rdfs:subClassOf ?parent . FILTER(isIRI(?parent)) }
}
ORDER BY ?class`,
    },
    {
      title: 'Why myocarditis is a cardiac disorder',
      summary: 'Finds the part-of path from where a disorder is located to the heart.',
      query: `PREFIX : <https://bio.example/>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?disorder ?location ?whole WHERE {
  ?disorder rdfs:subClassOf [ owl:onProperty :locatedIn ; owl:someValuesFrom ?location ] .
  ?location rdfs:subClassOf [ owl:onProperty :partOf ; owl:someValuesFrom ?whole ] .
}`,
    },
    {
      title: 'Classes without a label',
      summary: 'Returns the classes that the SHACL shape in this dataset reports.',
      query: `PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?class WHERE {
  ?class a owl:Class .
  FILTER(isIRI(?class))
  FILTER NOT EXISTS { ?class rdfs:label ?label }
}
ORDER BY ?class`,
    },
  ],
  tour: [
    'Run the hierarchy query. Myocarditis has only Disorder as a named parent.',
    'In the ontology editor, choose Inferred and then Classify tree to see it under cardiac disorder.',
    'Run the label query, then open the graph https://bio.example/shapes on the SHACL shapes page to see the rule behind it.',
  ],
  next: {
    label: 'Open the ontology editor',
    path: '/workbench/ontology',
    params: { iri: 'https://bio.example/Myocarditis' },
  },
};

const GEO: DemoPreset = {
  id: 'geo-demo',
  title: 'Geospatial network',
  summary:
    'Electrical substations with coordinates, joined by feeders that carry their length in kilometres.',
  file: 'geo-demo.ttl',
  mediaType: 'text/turtle',
  quads: 32,
  blankNodes: false,
  payload: `@prefix geo: <http://www.opengis.net/ont/geosparql#> .
@prefix grid: <https://grid.example/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .

grid:sub-east a grid:Substation ;
  rdfs:label "East Reserve Station" ;
  grid:role "reserve" ;
  geo:hasGeometry grid:sub-east-point ;
  grid:feeds grid:sub-bay ~ grid:feeder-east-bay {| grid:km 11.8 |} ,
    grid:sub-west ~ grid:feeder-east-west {| grid:km 19.4 |} .

grid:sub-bay a grid:Substation ;
  rdfs:label "Bay Switching Station" ;
  grid:role "switching" ;
  geo:hasGeometry grid:sub-bay-point ;
  grid:feeds grid:sub-north ~ grid:feeder-bay-north {| grid:km 4.2 |} .

grid:sub-west a grid:Substation ;
  rdfs:label "West Substation" ;
  grid:role "distribution" ;
  geo:hasGeometry grid:sub-west-point ;
  grid:feeds grid:sub-north ~ grid:feeder-west-north {| grid:km 5.1 |} .

grid:sub-north a grid:Substation ;
  rdfs:label "North Substation" ;
  grid:role "distribution" ;
  geo:hasGeometry grid:sub-north-point .

grid:sub-east-point geo:asWKT "POINT(-122.2712 37.8044)"^^geo:wktLiteral .
grid:sub-bay-point geo:asWKT "POINT(-122.3890 37.7890)"^^geo:wktLiteral .
grid:sub-west-point geo:asWKT "POINT(-122.4650 37.7680)"^^geo:wktLiteral .
grid:sub-north-point geo:asWKT "POINT(-122.4194 37.7749)"^^geo:wktLiteral .
`,
  queries: [
    {
      title: 'The three substations nearest an outage',
      summary: 'Ranks the substations by distance in metres from a reported point.',
      query: `PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
PREFIX grid: <https://grid.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?station ?label ?meters WHERE {
  ?station a grid:Substation ;
    rdfs:label ?label ;
    geo:hasGeometry/geo:asWKT ?wkt .
  BIND(geof:metricDistance(?wkt, "POINT(-122.4150 37.7780)"^^geo:wktLiteral) AS ?meters)
}
ORDER BY ?meters
LIMIT 3`,
    },
    {
      title: 'The shortest feeder route by length',
      summary: 'Finds the route from the reserve station with the fewest kilometres in total.',
      query: `PREFIX grid: <https://grid.example/>
PREFIX path: <urn:x-sparkles:path#>

SELECT ?hop ?from ?to ?totalKm WHERE {
  SERVICE path:search {
    [] path:source grid:sub-east ;
      path:target grid:sub-north ;
      path:predicate grid:feeds ;
      path:weight grid:km ;
      path:algorithm path:shortest ;
      path:edgeIndex ?hop ;
      path:edgeSubject ?from ;
      path:edgeObject ?to ;
      path:cost ?totalKm .
  }
}
ORDER BY ?hop`,
    },
    {
      title: 'Feeders and their lengths',
      summary: 'Reads the length that annotates each feeder.',
      query: `PREFIX grid: <https://grid.example/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>

SELECT ?from ?to ?km WHERE {
  ?feeder rdf:reifies <<( ?from grid:feeds ?to )>> ;
    grid:km ?km .
}
ORDER BY DESC(?km)`,
    },
  ],
  tour: [
    'Run the outage query to find the closest substation.',
    'Run the route query. Both routes take two hops, and the lengths decide between them.',
    'Open the map in Explore to see the feeders that leave the reserve station.',
  ],
  next: {
    label: 'See the feeders on the map',
    path: '/explore',
    params: { iri: 'https://grid.example/sub-east', map: '1' },
  },
};

export const DEMO_PRESETS: readonly DemoPreset[] = [OPS, DOCQA, BIO, GEO];

export const demoPreset = (id: string | null | undefined): DemoPreset | undefined =>
  DEMO_PRESETS.find((p) => p.id === id);

/** The query string of a preset's next page on the dataset it was loaded into. */
export const demoPageSearch = (page: DemoPage, dataset: string): string =>
  `?${new URLSearchParams({ ds: dataset, ...page.params })}`;

/** The payload as a file for the upload endpoint. */
export const demoFile = (p: DemoPreset): File =>
  new File([p.payload], p.file, { type: p.mediaType });
