<script lang="ts">
  // An editing form generated from SHACL shapes (docs/specs/U02-shape-driven-forms.md):
  // the fields the server's form model lists, grouped and ordered by the shapes, checked
  // in the browser on each change, previewed with the server's check and saved as one
  // commit on a branch or on main. A save sends the values the form loaded as the
  // expected values of the fields it changes, and a conflict shows them beside the stored
  // values and the person's own.
  import { resolve } from '$app/paths';
  import { untrack } from 'svelte';
  import * as api from '$lib/api';
  import type { Term } from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { MAIN, onBranch } from '$lib/branches';
  import { LABEL_IRIS } from '$lib/explore';
  import { fmtCount, fmtInt } from '$lib/format';
  import {
    blocking,
    changeCount,
    changeSet,
    checkField,
    choiceGroup,
    detachLost,
    entryOf,
    rebaseOrigins,
    storedEntry,
    fieldDomId,
    fieldKey,
    grouped,
    listItems,
    nestedField,
    optionOf,
    reachable,
    resultText,
    sameTerm,
    savePlan,
    templateFits,
    widgetOf,
    type Entry,
    type FieldResult,
    type FormField as Field,
    type FormModel,
    type FormNode,
    type Problem,
  } from '$lib/forms';
  import {
    checkForm,
    getForm,
    saveForm,
    type FieldConflict,
    type FormCheckAnswer,
    type FormSaveAnswer,
  } from '$lib/forms-api';
  import { displayIri, displayTerm, type PrefixMap } from '$lib/rdf';
  import DiffLines from './DiffLines.svelte';
  import FormField from './FormField.svelte';
  import Icon from './Icon.svelte';
  import NodeOptions from './NodeOptions.svelte';
  import {
    conflictField,
    initialOptions,
    optionFields,
    optionChecks,
    type Selection,
  } from '$lib/node-options';
  import NodeFields from './NodeFields.svelte';
  import TermView from './TermView.svelte';

  let {
    ds,
    iri,
    branch = $bindable(null),
    prefixes,
    title,
    oncancel,
    onsaved,
    ondraft,
    cls,
    shapes,
    graph,
    ifMatch,
    groups,
    onmodel,
  }: {
    /** The dataset (its main). */
    ds: string;
    /** The resource the form edits (empty for a new instance). */
    iri: string;
    /** A new instance of this class instead of `iri` (U02 Phase 2). */
    cls?: string;
    graph?: string;
    ifMatch?: string;
    /** The branch the form is open on; a save to a new session branch moves it there. */
    branch?: string | null;
    prefixes: PrefixMap;
    /** The resource's name in the header. */
    title?: string;
    oncancel?: () => void;
    onsaved?: (a: FormSaveAnswer) => void;
    /** Open the dialog that drafts shapes from the data (offered to admins). */
    ondraft?: () => void;
    /** Where the shapes come from, instead of the dataset's `forms` setting. */
    shapes?: 'guard' | 'graphs' | 'drafted' | 'skos';
    /**
     * Show only the fields of these property groups (by IRI), and not the properties the
     * shapes do not cover. The other fields keep their values.
     */
    groups?: string[];
    /** Called with each form model the form reads, so a host can check its graphs. */
    onmodel?: (m: FormModel) => void;
  } = $props();

  const lang = typeof navigator === 'undefined' ? 'en' : (navigator.language || 'en').slice(0, 2);

  let model = $state<FormModel | null>(null);
  let loadError = $state<string | null>(null);
  let loading = $state(false);
  /** The entries of every field by its key: the field id on the root, `{node} {id}` below. */
  let entries = $state<Record<string, Entry[]>>({});
  /** The nested children the form shows: stored ones and new ones, by blank label. */
  let nodes = $state<Record<string, FormNode>>({});
  let newNodes = 0;
  let message = $state('');
  let check = $state<{ answer: FormCheckAnswer; key: string; saveAgain?: boolean } | null>(null);
  let checking = $state(false);
  let checkError = $state<string | null>(null);
  let saving = $state(false);
  let saveError = $state<string | null>(null);
  let conflicts = $state<FieldConflict[] | null>(null);
  let summaryShown = $state(false);
  /** The change set the person was asked to confirm saving with problems. */
  let confirmed = $state<string | null>(null);
  let blockedWhy = $state<string | null>(null);
  let branchList = $state<api.Branch[]>([]);
  let summaryEl = $state<HTMLElement>();
  let ctl: AbortController | undefined;

  const STATE_MSG = 'This form cannot be saved.';

  let picks = $state<Selection>({});
  let stale = $state(false);
  const selected = $derived(model ? optionFields(model, picks['']) : []);
  function choose(key: string, index: number, option: number) {
    const node = key ? nodes[key] : model;
    if (!node || !model) return;
    const before = optionFields(node, picks[key]);
    picks[key][index] = option;
    const after = optionFields(node, picks[key]);
    for (const f of before) {
      if (!f.editable || after.some((x) => x.id === f.id)) continue;
      const id = fieldKey(key, f.id);
      entries[id] = entries[id].filter((e) => e.readOnly);
    }
    for (const f of after) {
      const id = fieldKey(key, f.id);
      if (!entries[id].length) entries[id] = entriesOf({ ...f, values: [] }, model);
      else if (widgetOf(f) !== before.find((x) => x.id === f.id)?.widget)
        entries[id] = entries[id].map((e) => ({
          ...entryOf(e.term, widgetOf(f), e.label, e.readOnly),
          from: e.from,
          reason: e.reason,
        }));
    }
    confirmed = null;
    check = null;
  }
  function failure(e: unknown) {
    if (e instanceof api.ApiError && e.status === 412) {
      stale = true;
      return 'The branch changed. Reload the form before saving.';
    }
    return api.errorMessage(e);
  }
  /** The widget of each field, by id. */
  const widgets = $derived(Object.fromEntries(selected.map((f) => [f.id, widgetOf(f)])));

  function entriesOf(f: Field, m: Pick<FormModel, 'editable'>): Entry[] {
    const w = widgetOf(f);
    // a list field edits the members of its list
    if (f.constraints.list) {
      const mw = f.constraints.list.memberWidget;
      return listItems(f).map((v) => storedEntry(v, mw));
    }
    const or = f.constraints.or;
    const out = f.values.map((v) => {
      if (!or) return storedEntry(v, w);
      const o = optionOf(f, v.term);
      return { ...storedEntry(v, or.options[o].widget), option: o };
    });
    // a nested field adds children with its button; radio groups and checkbox lists render
    // from the options, not from the entries
    if (!out.length && f.editable && m.editable && !choiceGroup(f, w) && !nestedField(f)) {
      const e = entryOf(null, w);
      if (w === 'text-lang') e.lang = f.constraints.languageIn?.[0] ?? lang;
      out.push(e);
    }
    return out;
  }

  async function load() {
    ctl?.abort();
    const c = (ctl = new AbortController());
    loading = true;
    loadError = null;
    try {
      const m = await getForm(ds, iri, {
        branch,
        graph,
        ifMatch,
        lang,
        nested: true,
        signal: c.signal,
        ...(cls ? { class: cls } : {}),
        ...(shapes ? { shapes } : {}),
      });
      if (c !== ctl) return;
      stale = false;
      saveError = checkError = null;
      picks = { '': initialOptions(m) };
      model = m;
      onmodel?.(m);
      const es: Record<string, Entry[]> = Object.fromEntries(
        m.fields.map((f) => [f.id, entriesOf(selected.find((x) => x.id === f.id) ?? f, m)]),
      );
      const ns: Record<string, FormNode> = {};
      for (const n of m.nestedNodes ?? []) {
        if (n.term.type !== 'bnode') continue;
        ns[n.term.value] = {
          key: n.term.value,
          term: n.term,
          fields: n.fields,
          alternatives: n.alternatives,
          isNew: false,
        };
        picks[n.term.value] = initialOptions(n);
        const active = optionFields(n, picks[n.term.value]);
        for (const f of n.fields)
          es[fieldKey(n.term.value, f.id)] = entriesOf(active.find((x) => x.id === f.id) ?? f, m);
      }
      nodes = ns;
      entries = es;
      check = null;
      conflicts = null;
      summaryShown = false;
      confirmed = null;
      blockedWhy = null;
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') return;
      if (c === ctl) loadError = api.errorMessage(e);
    } finally {
      if (c === ctl) loading = false;
    }
  }

  $effect(() => {
    void ds;
    void iri;
    void cls;
    void graph;
    void ifMatch;
    void shapes;
    untrack(() => load());
    return () => ctl?.abort();
  });

  /** The dataset's full-text index is ready: the entity pickers search with it. */
  let fullText = $state(false);
  $effect(() => {
    const name = ds;
    api.textStatus(name).then(
      (t) => {
        if (name === ds) fullText = t?.state === 'ready';
      },
      () => (fullText = false),
    );
  });

  $effect(() => {
    const name = ds;
    api.branches(name).then(
      (l) => {
        if (name === ds) branchList = l.branches;
      },
      () => (branchList = []),
    );
  });

  const editable = $derived(!!model?.editable);
  /** The terms of each field now. */
  const current = $derived(
    Object.fromEntries(Object.entries(entries).map(([id, es]) => [id, es.map((e) => e.term)])),
  );
  /** The stored value each of those terms started from. */
  const origins = $derived(
    Object.fromEntries(Object.entries(entries).map(([id, es]) => [id, es.map((e) => e.from)])),
  );
  /** The fields the form shows by key: the root's, and those of reachable children. */
  const liveFields = $derived.by(() => {
    const out: [string, Field][] = selected.map((f) => [f.id, f]);
    if (model)
      for (const r of reachable(model, current, nodes))
        for (const f of optionFields(r.node, picks[r.node.key]))
          out.push([fieldKey(r.node.key, f.id), f]);
    return out;
  });
  /** The browser's problems, by field (editable fields only: the others do not change). */
  const problems = $derived.by(() => {
    const out: Record<string, Problem[]> = {};
    for (const [key, f] of liveFields) {
      if (!f.editable || !editable) continue;
      const ps = checkField(f, current[key] ?? []);
      (entries[key] ?? []).forEach((e, i) => {
        if (e.error) ps.push({ index: i, message: e.error });
      });
      if (ps.length) out[key] = ps;
    }
    if (model && editable) {
      for (const [key, node] of [
        ['', model] as const,
        ...reachable(model, current, nodes).map((r) => [r.node.key, r.node] as const),
      ]) {
        const { checks, ambiguous } = optionChecks(node, picks[key], key, current);
        for (const f of checks) {
          const id = fieldKey(key, f.id);
          for (const p of checkField(f, current[id] ?? []))
            if (!out[id]?.some((x) => x.index === p.index && x.message === p.message))
              (out[id] ??= []).push(p);
        }
        for (const id of ambiguous)
          (out[id] ??= []).push({
            index: null,
            message: 'matches more than one sh:xone alternative',
          });
      }
    }
    return out;
  });
  const problemCount = $derived(Object.values(problems).reduce((n, p) => n + p.length, 0));
  const changes = $derived(
    model ? changeSet(model, current, nodes, origins) : { changes: [], expect: {} },
  );
  /** A new instance's save writes its type even when no field has a value. */
  const nChanges = $derived(changeCount(changes) + (cls ? 1 : 0));
  const changeKey = $derived(JSON.stringify(changes));
  const checkCurrent = $derived(!!check && check.key === changeKey);
  const results = $derived(checkCurrent ? (check?.answer.validation.results ?? []) : []);
  const resultsByField = $derived.by(() => {
    const out: Record<string, FieldResult[]> = {};
    for (const r of results) if (r.field) (out[resultKey(r)] ??= []).push(r);
    return out;
  });
  const otherResults = $derived(results.filter((r) => !r.field));
  const rejected = $derived(checkCurrent && check?.answer.preview.outcome === 'rejected');
  const plan = $derived(
    model
      ? savePlan(
          model.guard,
          problemCount,
          checkCurrent && check
            ? {
                conforms: check.answer.validation.conforms,
                rejected: check.answer.preview.outcome === 'rejected',
                current: true,
              }
            : null,
        )
      : 'blocked',
  );
  const confirming = $derived(confirmed !== null && confirmed === changeKey);
  /** The resource's name: the given title, its label in the form, or its IRI. */
  const name = $derived.by(() => {
    if (title) return title;
    const f = model?.fields.find((x) => LABEL_IRIS.includes(x.path) && x.values.length);
    const v = f?.values.find((x) => x.term.type === 'literal');
    return v && v.term.type === 'literal' ? v.term.value : displayIri(iri, prefixes);
  });
  const heading = $derived(cls ? `New ${displayIri(cls, prefixes)}` : `Edit ${name}`);
  const openBranch = $derived(model?.branch ?? branch ?? MAIN);
  const branchInfo = $derived(branchList.find((b) => b.name === openBranch));

  function body() {
    return {
      ...(cls ? { class: cls } : { focus: iri }),
      graph,
      // A server-created session branch has no revision on the opened branch.
      // Its first redirected edit still carries the per-field expectations.
      ifMatch: ifMatch ?? (model?.save.branch === openBranch ? model.etag : undefined),
      ...(openBranch !== MAIN ? { branch: openBranch } : {}),
      ...(shapes ? { shapes } : {}),
      changes: changes.changes,
      expect: changes.expect,
      ...(changes.nested ? { nested: changes.nested } : {}),
      ...(message.trim() ? { message: message.trim() } : {}),
    };
  }

  // Recheck the exact same edits against a newer revision of the same branch.
  // Only a deliberate choice for every conflicting field unblocks another save.
  // Never retry the write, rebase a scoped edit or follow a replacement branch.
  async function reviewConflict(
    e: unknown,
    owner: AbortController | undefined,
    key: string,
    saveAgain = false,
  ) {
    if (
      !(e instanceof api.ApiError) ||
      e.status !== 412 ||
      !model?.etag ||
      graph ||
      ifMatch ||
      cls ||
      owner !== ctl
    )
      return null;
    const original = model;
    const identity = (tag?: string) => tag?.match(/^W\/"(.+):[0-9]+:ttl"$/)?.[1];
    const id = identity(original.etag);
    if (!id) return null;
    try {
      const latest = await getForm(ds, iri, {
        branch,
        lang,
        shapes,
        nested: true,
        signal: owner?.signal,
      });
      if (
        owner !== ctl ||
        key !== changeKey ||
        !latest.editable ||
        latest.branch !== original.branch ||
        latest.save.branch !== original.branch ||
        identity(latest.etag) !== id
      )
        return null;
      const preview = await checkForm(ds, { ...body(), ifMatch: latest.etag }, owner?.signal);
      if (
        owner !== ctl ||
        owner?.signal.aborted ||
        key !== changeKey ||
        preview.branch !== original.branch ||
        preview.preview.outcome === 'precondition-failed'
      )
        return null;
      original.etag = latest.etag;
      original.commit = latest.commit;
      original.guard = latest.guard;
      confirmed = null;
      if (preview.conflicts?.length) {
        conflicts = preview.conflicts;
        check = null;
        showSummary('Some of these fields changed since you opened the form.');
      } else {
        conflicts = null;
        check = { answer: preview, key, saveAgain };
        checkError = saveError = blockedWhy = null;
        summaryShown = false;
      }
      return preview;
    } catch {
      return null;
    }
  }

  async function runCheck(): Promise<FormCheckAnswer | null> {
    if (stale || !nChanges) return null;
    const key = changeKey;
    const owner = ctl;
    // A failed or incomplete recheck must not leave an earlier approval current.
    check = null;
    checking = true;
    checkError = null;
    try {
      const answer = await checkForm(ds, body(), owner?.signal);
      if (owner !== ctl || owner?.signal.aborted || key !== changeKey) return null;
      check = { answer, key };
      if (answer.conflicts?.length) {
        conflicts = answer.conflicts;
        showSummary('Some of these fields changed since you opened the form.');
      }
      return answer;
    } catch (e) {
      const preview = await reviewConflict(e, owner, key);
      if (preview) return preview;
      if (owner === ctl) checkError = failure(e);
      return null;
    } finally {
      checking = false;
    }
  }

  function showSummary(why: string | null = null) {
    blockedWhy = why;
    summaryShown = true;
    queueMicrotask(() => summaryEl?.focus());
  }

  async function onSave() {
    if (
      stale ||
      !model ||
      !nChanges ||
      saving ||
      checking ||
      loading ||
      loadError ||
      (graph && !ifMatch)
    )
      return;
    if (!editable) return showSummary(STATE_MSG);
    if (conflicts?.length) return showSummary('Choose a value for each field that changed.');
    let p = plan;
    if (p === 'check') {
      const a = await runCheck();
      if (!a && conflicts?.length) return;
      if (!a) return showSummary(checkError ?? 'The changes could not be checked.');
      if (a.conflicts?.length) return;
      // A stale check can refresh the guard as well as the validation results.
      p = a.preview.outcome === 'rejected' ? 'blocked' : plan;
      if (p === 'check') return;
    }
    if (p === 'blocked')
      return showSummary(
        'The write-time guard would reject this change. Fix the problems below and save again.',
      );
    if (p === 'confirm' && !confirming) {
      confirmed = changeKey;
      return showSummary(null);
    }
    await doSave();
  }

  async function doSave() {
    saving = true;
    saveError = null;
    confirmed = null;
    const owner = ctl;
    const key = changeKey;
    try {
      const r = await saveForm(ds, body());
      if (owner !== ctl || owner?.signal.aborted) return;
      if ('conflict' in r) {
        conflicts = r.conflict;
        showSummary('Some of these fields changed since you opened the form.');
        return;
      }
      const a = r.saved;
      const where = a.branch === MAIN ? 'main' : `branch ${a.branch}`;
      toasts.push(
        'success',
        a.committed ? `Saved commit ${a.commit.seq} to ${where}` : 'Nothing changed',
        a.branchCreated ? `The branch ${a.branch} was created for your edits.` : undefined,
      );
      message = '';
      if (a.branch !== openBranch) branch = a.branch === MAIN ? null : a.branch;
      onsaved?.(a);
      // a new instance's page moves to the resource it made
      if (cls || graph) return;
      await load();
      api.branches(ds).then(
        (l) => (branchList = l.branches),
        () => {},
      );
    } catch (e) {
      if ((await reviewConflict(e, owner, key, true)) || owner !== ctl) return;
      saveError = failure(e);
      showSummary(saveError);
    } finally {
      saving = false;
    }
  }

  /** The state key of a conflict's field. */
  function conflictKey(c: FieldConflict) {
    return fieldKey(c.node?.type === 'bnode' ? c.node.value : null, c.id);
  }

  /** Resolve a conflict: the stored values become the loaded ones, and `take` copies them. */
  function resolveConflict(c: FieldConflict, take: boolean) {
    const key = conflictKey(c);
    const f = conflictField(model, nodes, c);
    if (!f || !model) return;
    let from: (Term | undefined)[] | null = null;
    if (!take && f.addable === false && !f.constraints.list) {
      const loaded = f.values.map((v) => v.term);
      from = rebaseOrigins(loaded, c.now, current[key] ?? [], origins[key] ?? []);
      if (!from) {
        toasts.push(
          'error',
          'These values cannot be kept',
          'Another commit changed this field, and the form cannot tell which statement each of your values belongs to. Take the stored values and make your change again.',
        );
        return;
      }
    }
    if (!take && f.constraints.node?.length) {
      // the person keeps a child that another commit removed: it is saved as a new child
      // with all its values, and so are the stored children under it
      const lost = (entries[key] ?? [])
        .map((e) => e.term)
        .filter(
          (t): t is Term =>
            t?.type === 'bnode' && !!nodes[t.value] && !c.now.some((n) => sameTerm(n, t)),
        )
        .map((t) => t.value as string);
      if (lost.length) {
        const detached = detachLost(nodes, current, lost, key);
        if (!detached) {
          toasts.push(
            'error',
            'This child cannot be kept',
            'Another commit removed it, and the form cannot write it again whole. Take the stored values or reload the form.',
          );
          return;
        }
        nodes = detached;
      }
    }
    const graph = model.graph;
    // a list field's conflict names the members of its list
    f.values = f.constraints.list
      ? [
          {
            term: f.values[0]?.term ?? { type: 'bnode', value: 'list' },
            graph,
            items: c.now.map((term) => ({ term, graph })),
          },
        ]
      : c.now.map((term) => ({ term, graph }));
    if (take) entries[key] = entriesOf(fieldOf(key) ?? f, model);
    else if (from) entries[key] = entries[key].map((e, i) => ({ ...e, from: from[i] }));
    confirmed = null;
    check = null;
    conflicts = (conflicts ?? []).filter((x) => conflictKey(x) !== key);
    if (!conflicts.length) conflicts = null;
  }

  /** Whether a field can take a new nested child: it can grow and a template fits its `sh:node` shapes. */
  function canAdd(f: Field) {
    return (
      editable &&
      f.editable &&
      f.addable !== false &&
      nestedField(f) &&
      !!model?.templates?.some((t) => templateFits(t, f))
    );
  }

  /** Add a new nested child to the field `f` of `owner` (the root when null). */
  function addChild(owner: string | null, f: Field) {
    const t = model?.templates?.find((x) => templateFits(x, f));
    if (!t || !model) return;
    newNodes += 1;
    const key = `new${newNodes}`;
    const term: Term = { type: 'bnode', value: key };
    // a new child's fields copy the template's, so that each child has its own
    const fields: Field[] = JSON.parse(JSON.stringify(t.fields));
    nodes[key] = { key, term, fields, alternatives: t.alternatives, isNew: true };
    picks[key] = initialOptions(t);
    for (const tf of fields) entries[fieldKey(key, tf.id)] = entriesOf(tf, model);
    const k = fieldKey(owner, f.id);
    entries[k] = [...(entries[k] ?? []).filter((e) => e.term), entryOf(term, 'nested')];
  }

  function changeBranch(b: string) {
    branch = b === MAIN ? null : b;
    load();
  }

  function focusField(id: string, ev: Event) {
    ev.preventDefault();
    const el = document.getElementById(fieldDomId(id));
    el?.scrollIntoView({ block: 'center' });
    el?.focus();
  }

  /** The field of a state key. */
  function fieldOf(key: string) {
    return liveFields.find(([k]) => k === key)?.[1];
  }
  /** The state key of a result's field. */
  function resultKey(r: FieldResult) {
    return fieldKey(r.node?.type === 'bnode' ? r.node.value : null, r.field ?? '');
  }
  const valuesText = (ts: Term[]) =>
    ts.length ? ts.map((t) => displayTerm(t, prefixes)).join(', ') : 'no value';
  const mine = (id: string) => valuesText((current[id] ?? []).filter((t): t is Term => t !== null));

  const OUTCOME: Record<string, string> = {
    commit: 'The save would commit.',
    'no-change': 'The save would change nothing.',
    rejected: 'The write-time guard would reject the save.',
    'storage-refused': 'The storage limit would refuse the save.',
    'precondition-failed': 'A precondition would fail.',
  };
  const summaryCount = $derived(
    problemCount +
      results.filter(blocking).length +
      (conflicts?.length ?? 0) +
      (blockedWhy ? 1 : 0),
  );
</script>

{#snippet child(term: Term)}
  {@const k = term.type === 'bnode' ? term.value : ''}
  {#if nodes[k]}
    <NodeFields
      node={nodes[k]}
      {picks}
      {choose}
      path={[k]}
      {nodes}
      bind:entries
      {editable}
      {problems}
      results={resultsByField}
      {ds}
      {prefixes}
      {lang}
      {fullText}
      {canAdd}
      addchild={addChild}
    />
  {:else}
    <TermView {term} {prefixes} />
  {/if}
{/snippet}

<section class="sf" aria-label={heading}>
  <header class="sf-head">
    <div class="sf-title">
      <h2>
        <Icon name="pencil" size={14} />
        {heading}
      </h2>
      {#if model?.types.length}
        <span class="faint small">{model.types.map((t) => displayIri(t, prefixes)).join(', ')}</span
        >
      {/if}
    </div>
    {#if branchList.length > 1}
      <label class="branch-pick small">
        <span class="faint">Branch</span>
        <select
          class="select"
          value={openBranch}
          onchange={(e) => changeBranch(e.currentTarget.value)}
          disabled={saving}
        >
          {#each branchList as b (b.name)}<option value={b.name}>{b.name}</option>{/each}
          {#if !branchList.some((b) => b.name === openBranch)}<option value={openBranch}
              >{openBranch}</option
            >{/if}
        </select>
      </label>
    {/if}
  </header>

  {#if loading && !model}
    <p class="faint row"><span class="spinner"></span> Reading the form…</p>
  {:else if loadError}
    <div class="error-box" role="alert">{loadError}</div>
  {:else if model}
    {@const m = model}
    <div class="sf-meta small">
      <span>
        Shapes: {m.shapes.source === 'guard'
          ? 'write-time guard'
          : m.shapes.source === 'graphs'
            ? 'shapes graphs'
            : m.shapes.source === 'skos'
              ? 'built-in SKOS shapes'
              : 'drafted from the data'}
        ({m.shapes.nodeShapes.length}
        {m.shapes.nodeShapes.length === 1 ? 'shape' : 'shapes'})
      </span>
      <details class="view-shapes">
        <summary>View shapes</summary>
        <ul class="mono">
          {#each m.shapes.nodeShapes as s (s)}<li>{displayIri(s, prefixes)}</li>{/each}
        </ul>
        {#if m.shapes.unknownHints.length}
          <p class="faint">
            Unsupported editors and viewers, shown with the default widget:
            {m.shapes.unknownHints.map((h) => displayIri(h, prefixes)).join(', ')}
          </p>
        {/if}
        {#each m.fields.filter((f) => f.sources.length > 1) as f (f.id)}
          <p class="faint">
            {f.label} is constrained by {f.sources
              .map((s) => displayIri(s, prefixes))
              .join(' and ')}.
          </p>
        {/each}
      </details>
    </div>

    {#if m.shapes.source === 'drafted'}
      <p class="banner warn small" role="note">Shapes drafted from the data, not enforced.</p>
    {/if}
    {#if openBranch !== MAIN}
      <p class="banner small" role="status">
        <Icon name="branch" size={12} />
        <span
          >Editing on branch <strong>{openBranch}</strong>{branchInfo
            ? `: ${fmtInt(branchInfo.ahead)} ${branchInfo.ahead === 1 ? 'commit' : 'commits'}`
            : ''}.</span
        >
        <a
          class="btn sm"
          href="{resolve('/datasets/[name]/merge', { name: ds })}?source={encodeURIComponent(
            openBranch,
          )}">Review and merge</a
        >
      </p>
    {:else if m.save.to === 'branch' && editable}
      <p class="banner small" role="note">
        <Icon name="branch" size={12} />
        {m.save.mainProtected ? 'main is protected, so saves' : 'Saves'} go to branch
        <strong>{m.save.branch}</strong>{m.save.exists ? '' : ', which the first save creates'}.
      </p>
    {/if}
    {#if !editable}
      <p class="faint small">
        This form is read-only because it shows a past state or you do not have permission to save.
      </p>
    {/if}

    {#if m.shapes.missing}
      <p class="faint">{m.shapes.missing}</p>
    {/if}
    {#if m.fields.length === 0}
      <div class="empty-form">
        <p>No shape describes this resource.</p>
        {#if auth.can(ds, 'admin')}
          {#if ondraft}
            <button type="button" class="btn sm" onclick={ondraft}>Draft shapes</button>
          {:else}
            <a class="btn sm" href="{resolve('/explore')}?tab=schema">Draft shapes in Explore</a>
          {/if}
        {/if}
      </div>
    {/if}

    {#if summaryShown && summaryCount > 0}
      <div class="summary" role="alert" tabindex="-1" bind:this={summaryEl}>
        <h3>
          {summaryCount === 1 ? 'There is 1 problem' : `There are ${fmtInt(summaryCount)} problems`}
        </h3>
        {#if blockedWhy}<p>{blockedWhy}</p>{/if}
        <ul>
          {#each Object.entries(problems) as [id, ps] (id)}
            {#each ps as p, i (i)}
              <li>
                <a href="#{fieldDomId(id)}" onclick={(e) => focusField(id, e)}
                  >{fieldOf(id)?.label}: {p.message}</a
                >
              </li>
            {/each}
          {/each}
          {#each results.filter((r) => r.field) as r, i (i)}
            {@const rk = resultKey(r)}
            <li>
              <a href="#{fieldDomId(rk)}" onclick={(e) => focusField(rk, e)}
                >{fieldOf(rk)?.label}: {resultText(r)}</a
              >
            </li>
          {/each}
          {#each otherResults as r, i (i)}
            <li>{displayTerm(r.focusNode, prefixes)}: {resultText(r)}</li>
          {/each}
          {#each conflicts ?? [] as c (conflictKey(c))}
            <li>
              <a href="#conflict-{fieldDomId(conflictKey(c))}"
                >{conflictField(model, nodes, c)?.label ?? c.id}: changed since you opened the form</a
              >
            </li>
          {/each}
        </ul>
      </div>
    {/if}

    {#if conflicts?.length}
      <section class="conflicts" aria-label="Conflicting changes">
        <h3>Changed since you opened the form</h3>
        {#each conflicts as c (conflictKey(c))}
          {@const f = conflictField(model, nodes, c)}
          <div class="conflict" id="conflict-{fieldDomId(conflictKey(c))}" tabindex="-1">
            <strong>{f?.label ?? c.id}</strong>
            <dl>
              <dt>You loaded</dt>
              <dd>
                {valuesText(
                  f?.constraints.list
                    ? listItems(f).map((v) => v.term)
                    : (f?.values.map((v) => v.term) ?? []),
                )}
              </dd>
              <dt>Stored now</dt>
              <dd>{valuesText(c.now)}</dd>
              <dt>Yours</dt>
              <dd>{mine(conflictKey(c))}</dd>
            </dl>
            <div class="row">
              <button type="button" class="btn sm" onclick={() => resolveConflict(c, false)}
                >Keep mine</button
              >
              <button type="button" class="btn sm" onclick={() => resolveConflict(c, true)}
                >Take the stored values</button
              >
            </div>
          </div>
        {/each}
      </section>
    {/if}

    <form
      class="sf-body"
      novalidate
      onsubmit={(e) => {
        e.preventDefault();
        onSave();
      }}
    >
      <NodeOptions model={m} node="" selection={picks} {choose} disabled={!editable || saving} />
      {#if stale}<div class="banner warn">
          The branch changed. <button type="button" class="btn sm" onclick={load}
            >Reload form and discard edits</button
          >
        </div>{/if}
      {#each grouped( { ...m, fields: selected } ).filter((g) => !groups || (g.group && groups.includes(g.group.iri ?? ''))) as g (g.group?.iri ?? '')}
        <fieldset class="group" disabled={saving}>
          {#if g.group}<legend>{g.group.label}</legend>{:else}<legend class="sr">Fields</legend
            >{/if}
          {#each g.fields as f (f.id)}
            <FormField
              field={f}
              widget={widgets[f.id] ?? 'term'}
              bind:entries={entries[f.id]}
              editable={editable && f.editable}
              problems={problems[f.id] ?? []}
              results={resultsByField[f.id] ?? []}
              {ds}
              {prefixes}
              {lang}
              {fullText}
              child={nestedField(f) ? child : undefined}
              onaddchild={canAdd(f) ? () => addChild(null, f) : undefined}
            />
          {/each}
        </fieldset>
      {/each}

      {#if m.other.length && !groups}
        <fieldset class="group other">
          <legend>Other properties <span class="faint">not in the shapes</span></legend>
          {#if m.closed}
            <p class="problem small">
              A shape of this resource is closed, so these properties violate it.
            </p>
          {/if}
          <table class="props">
            <tbody>
              {#each m.other as o (o.predicate)}
                <tr>
                  <th title={o.predicate}>{displayIri(o.predicate, prefixes)}</th>
                  <td>
                    {#each o.values as v, i (i)}<div>
                        <TermView term={v.term} {prefixes} />
                      </div>{/each}
                  </td>
                  <td class="faint small">read-only</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </fieldset>
      {/if}

      {#if checkCurrent && check}
        {@const a = check.answer}
        <section class="preview small" aria-label="Preview" aria-live="polite">
          {#if check.saveAgain}
            <p>
              The branch changed elsewhere. Review this updated preview and save again to apply your
              edits.
            </p>
          {/if}
          <p>
            <strong>{OUTCOME[a.preview.outcome] ?? a.preview.outcome}</strong>
            {#if a.preview.commit}
              {fmtInt(a.preview.commit.inserted)} added, {fmtInt(a.preview.commit.deleted)} removed.
            {/if}
            {#if a.branch !== MAIN}<span class="faint">On branch {a.branch}.</span>{/if}
          </p>
          {#if a.preview.changes?.quads.length}
            <DiffLines
              quads={a.preview.changes.quads}
              total={a.preview.changes.total}
              label="Changes the save would make"
              maxHeight={180}
              ds={onBranch(ds, a.branch)}
            />
          {/if}
          {#if a.validation.withheld}
            <p class="faint">
              Validation results are hidden because you cannot read the whole dataset.
            </p>
          {:else if a.validation.timedOut}
            <p class="warn-text">
              Validation did not finish within 10 s. Saving follows the guard's mode.
            </p>
          {:else if a.validation.conforms}
            <p class="ok-text">The resource conforms to its shapes after the change.</p>
          {:else if a.validation.results}
            <p class="warn-text">
              {fmtInt(a.validation.results.length)}
              {a.validation.results.length === 1 ? 'result' : 'results'} against the shapes, shown under
              their fields.
            </p>
            {#if otherResults.length}
              <ul>
                {#each otherResults as r, i (i)}
                  <li>
                    {displayTerm(r.focusNode, prefixes)}: {resultText(r)}
                  </li>
                {/each}
              </ul>
            {/if}
          {/if}
        </section>
      {/if}
      {#if checkError}<p class="problem small" role="alert">{checkError}</p>{/if}

      {#if editable && m.fields.some((f) => f.editable)}
        <div class="bar">
          <span class="counts small" aria-live="polite">
            {fmtCount(problemCount, 'problem')} · {fmtCount(nChanges, 'change')}
            {#if rejected}<span class="problem"> · the guard would reject it</span>{/if}
          </span>
          <label class="msg small">
            <span>Message</span>
            <input
              class="input"
              bind:value={message}
              placeholder="What changed and why"
              maxlength="2000"
            />
          </label>
          <div class="actions">
            <button
              type="button"
              class="btn sm"
              disabled={stale || !nChanges || checking}
              onclick={runCheck}
            >
              {#if checking}<span class="spinner"></span>{/if} Preview
            </button>
            {#if oncancel}
              <button type="button" class="btn sm ghost" onclick={oncancel}>Cancel</button>
            {/if}
            {#if confirming}
              <button type="button" class="btn sm danger" onclick={doSave} disabled={saving}
                >Save with problems</button
              >
            {:else}
              <button type="submit" class="btn sm primary" disabled={stale || !nChanges || saving}>
                {#if saving}<span class="spinner"></span>{/if} Save
              </button>
            {/if}
          </div>
        </div>
        {#if confirming}
          <p class="small warn-text" role="status">
            The change has problems that the dataset's guard does not block. Save it anyway, or fix
            them first.
          </p>
        {/if}
        {#if saveError && !summaryShown}<p class="problem small">{saveError}</p>{/if}
      {/if}
    </form>
  {/if}
</section>

<style>
  .sf {
    display: grid;
    gap: 8px;
    min-width: 0;
  }
  .sf-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    justify-content: space-between;
  }
  .sf-title {
    display: grid;
    gap: 2px;
    min-width: 0;
  }
  .sf-title h2 {
    font-size: var(--fs-md);
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0;
    overflow-wrap: anywhere;
  }
  .branch-pick {
    display: inline-flex;
    gap: 6px;
    align-items: center;
  }
  .sf-meta {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 12px;
    align-items: baseline;
    color: var(--text-2);
  }
  .view-shapes summary {
    cursor: pointer;
    color: var(--iri);
  }
  .view-shapes ul {
    margin: 4px 0;
    padding-left: 18px;
  }
  .banner {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin: 0;
    padding: 6px 10px;
    border-radius: var(--r);
    background: var(--surface-2);
    border: 1px solid var(--border);
  }
  .banner.warn {
    background: color-mix(in srgb, var(--warn) 10%, var(--surface));
  }
  .empty-form {
    display: grid;
    gap: 6px;
    justify-items: start;
  }
  .summary {
    border: 1px solid color-mix(in srgb, var(--danger) 40%, transparent);
    background: var(--danger-soft);
    border-radius: var(--r);
    padding: 8px 12px;
  }
  .summary:focus {
    outline: 2px solid var(--danger);
    outline-offset: 2px;
  }
  .summary h3 {
    font-size: var(--fs-sm);
    margin: 0 0 4px;
  }
  .summary p {
    margin: 0 0 4px;
    font-size: var(--fs-sm);
  }
  .summary ul {
    margin: 0;
    padding-left: 18px;
    font-size: var(--fs-sm);
  }
  .summary a {
    color: var(--danger);
  }
  .conflicts {
    display: grid;
    gap: 6px;
  }
  .conflicts h3 {
    font-size: var(--fs-sm);
    margin: 0;
  }
  .conflict {
    border: 1px solid var(--border);
    border-radius: var(--r);
    padding: 8px 10px;
    display: grid;
    gap: 4px;
    font-size: var(--fs-sm);
  }
  .conflict dl {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: 2px 10px;
    margin: 0;
  }
  .conflict dt {
    color: var(--text-2);
  }
  .conflict dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .sf-body {
    display: grid;
    gap: 8px;
    min-width: 0;
  }
  .group {
    border: 0;
    border-top: 1px solid var(--border);
    margin: 0;
    padding: 6px 0 0;
    min-width: 0;
  }
  .group legend {
    font-size: var(--fs-xs);
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--text-2);
    padding: 0 6px 0 0;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
  .props {
    width: 100%;
    font-size: var(--fs-sm);
    border-collapse: collapse;
  }
  .props th {
    text-align: left;
    font-weight: 500;
    color: var(--iri);
    padding: 2px 8px 2px 0;
    vertical-align: top;
    overflow-wrap: anywhere;
  }
  .props td {
    padding: 2px 0;
    vertical-align: top;
  }
  .preview {
    border: 1px solid var(--border);
    border-radius: var(--r);
    padding: 8px 10px;
    display: grid;
    gap: 4px;
    background: var(--surface-2);
  }
  .preview p {
    margin: 0;
  }
  .bar {
    position: sticky;
    bottom: 0;
    display: flex;
    flex-wrap: wrap;
    align-items: end;
    gap: 8px;
    padding: 8px 0 4px;
    background: var(--surface);
    border-top: 1px solid var(--border);
  }
  .counts {
    color: var(--text-2);
    flex: 1 1 100%;
  }
  .msg {
    display: grid;
    gap: 2px;
    flex: 1 1 180px;
    color: var(--text-2);
  }
  .actions {
    display: flex;
    gap: 6px;
    flex-wrap: wrap;
  }
  .problem {
    color: var(--danger);
    margin: 0;
  }
  .warn-text {
    color: var(--warn);
  }
  .ok-text {
    color: var(--ok);
  }
  .small {
    font-size: var(--fs-xs);
  }
</style>
