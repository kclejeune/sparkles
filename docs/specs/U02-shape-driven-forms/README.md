# U02: Editing forms generated from SHACL shapes

> **Status:** implemented in part

Forms edit literal and IRI values, nested blank-node children, SHACL 1.2 lists and
value-level `sh:or` and `sh:xone` alternatives, with previews, branch saves, conflict
handling, DASH hints, new instances and entity search. Each save is one guarded commit.
Checks discover shape-dependent targets beyond two hops and refuse incomplete admission.

## Documents

* [Design and acceptance](SPEC.md).
* [Delivery record](OUTCOME.md).
* [Provenance](SPEC.md#provenance).

## User guides

* [Editing forms](../../USAGE.md#editing-forms).
* [Forms API](../../API.md#editing-forms).
* [Capabilities and limits](../../visualization/README.md#web-ui).

Forms expose node-level alternatives and show values from blank-named graphs
read-only. Values of sequence, alternative and repeated paths are edited where the path
names one triple, and checks complete for shapes whose targets and queries read the data
within the discovery allowance. [C29](../C29-bounded-view-preparation/README.md) supplies the controlled physical
readers shared across guarded reads and form preparation. Ordinary SHACL validation has its
own supported language and resource contract.
