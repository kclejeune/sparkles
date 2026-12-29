<script lang="ts" module>
  import type { MaterializationPin, WhyContext, WhyTriple } from '$lib/why';
  import type { DiagnosticFinding, JustificationInputs } from '$lib/api';

  import type { KeptClause } from '$lib/classification-read';
  import type { Facts } from '$lib/consequences';
  type ProofTarget =
    | { kind: 'ontology'; clause: KeptClause }
    | {
        kind: 'triple';
        triple: WhyTriple;
        context?: WhyContext;
        title?: string;
        badge?: string;
        pinnedMaterialization?: MaterializationPin | null;
        past?: boolean;
      }
    | {
        /** An inference that a previewed write loses. */
        kind: 'prior';
        triple: WhyTriple;
        /** The commit the preview read. */
        commit: number;
        /** The comparison's profile, or '' for the recorded program. */
        profile: string;
      }
    | {
        /** An inference that only holds once a previewed write commits. */
        kind: 'candidate';
        triple: WhyTriple;
        /** The commit the preview read. */
        commit: number;
        facts: Facts;
        /** The comparison's profile, or '' for the recorded program. */
        profile: string;
      }
    | {
        kind: 'class';
        classIri: string;
        commit: number;
        profile?: string;
        inputs?: JustificationInputs;
        scopeNotice?: string;
        stale?: boolean | null;
        commitsSince?: number | null;
        title?: string;
        subtitle?: string;
        finding?: DiagnosticFinding;
      }
    | {
        kind: 'sameAs';
        subject: string;
        object: string;
        cluster?: string[];
        pinnedMaterialization?: MaterializationPin | null;
        past?: boolean;
      };

  export type WhyDrawerTarget = ProofTarget & {
    /** The control that opened the proof, when the caller has one. */
    opener?: HTMLElement;
  };
</script>

<script lang="ts">
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import { OWL_SAME_AS } from '$lib/reasoning-ux';
  import type { WhyTriple as Triple } from '$lib/why';
  import { auth } from '$lib/auth.svelte';
  import { cachedServerInfo, type SupportFact } from '$lib/api';
  import { splitTarget } from '$lib/branches';
  import PriorProof from './PriorProof.svelte';
  import SupportRemovalPreview from './SupportRemovalPreview.svelte';
  import Icon from './Icon.svelte';
  import JustificationPanel from './JustificationPanel.svelte';
  import KeptSupport from './KeptSupport.svelte';
  import CandidateProof from './CandidateProof.svelte';
  import TermView from './TermView.svelte';
  import WhyPanel from './WhyPanel.svelte';

  let {
    ds,
    target,
    prefixes = {},
    allowRepair = false,
    onshow,
    onopen,
    onclose,
  }: {
    /** Dataset target (e.g. `ds` or `ds@branch`). */
    ds: string;
    /** Target to explain, or null when closed. */
    target: WhyDrawerTarget | null;
    prefixes?: PrefixMap;
    /** Whether a caller who may write the dataset is offered repairs. */
    allowRepair?: boolean;
    /** Optional callback to highlight premise triples on an active graph canvas. */
    onshow?: (triples: Triple[]) => void;
    /** Navigate to a clicked IRI inside the proof or justification. */
    onopen?: (iri: string) => void;
    onclose: () => void;
  } = $props();

  const source = $derived(splitTarget(ds));
  let writable = $state(false);
  let removal = $state<SupportFact | null>(null);
  const permitted = $derived(allowRepair && auth.can(source.name, 'write'));
  $effect(() => {
    void ds;
    writable = false;
    removal = null;
    if (!permitted || target?.kind !== 'class') return;
    let current = true;
    void cachedServerInfo()
      .then((info) => {
        if (current) writable = !info.readOnly;
      })
      .catch(() => {});
    return () => {
      current = false;
    };
  });
  const uid = $props.id();
  const titleId = `why-drawer-title-${uid}`;
  let backdropPress = false;
  let sameAsPair = $state<{ s: string; o: string } | null>(null);

  $effect(() => {
    if (target?.kind === 'sameAs') {
      sameAsPair = { s: target.subject, o: target.object };
    } else {
      sameAsPair = null;
    }
  });

  const activeSameAsTriple = $derived<Triple | null>(
    target?.kind === 'sameAs' && sameAsPair
      ? {
          s: { type: 'uri', value: sameAsPair.s },
          p: { type: 'uri', value: OWL_SAME_AS },
          o: { type: 'uri', value: sameAsPair.o },
        }
      : null,
  );

  function ownFocus(dialog: HTMLDialogElement) {
    const doc = dialog.ownerDocument;
    const previous = doc.activeElement;
    const opener =
      target?.opener ??
      (previous instanceof HTMLElement && previous !== doc.body ? previous : null);
    const candidates: HTMLElement[] = opener ? [opener] : [];
    for (let ancestor = opener?.parentElement; ancestor; ancestor = ancestor.parentElement) {
      if (ancestor.matches('[tabindex], dialog')) candidates.push(ancestor);
    }
    const workspace = dialog.closest<HTMLElement>('main[tabindex]');
    if (workspace) candidates.push(workspace);

    backdropPress = false;
    dialog.showModal();

    return {
      destroy() {
        dialog.close();
        // Native close can restore the previously focused element even when a different
        // control invoked the proof. Removing the dialog can also leave focus on the body.
        queueMicrotask(() => {
          const active = doc.activeElement;
          if (
            active &&
            active !== previous &&
            active !== doc.body &&
            active !== doc.documentElement
          )
            return;
          for (const candidate of candidates) {
            if (!candidate.isConnected) continue;
            if (candidate !== doc.activeElement) candidate.focus({ preventScroll: true });
            if (candidate.contains(doc.activeElement)) break;
          }
        });
      },
    };
  }

  function hitBackdrop(e: MouseEvent, dialog: HTMLDialogElement) {
    if (e.target !== dialog) return false;
    const { left, right, top, bottom } = dialog.getBoundingClientRect();
    return e.clientX < left || e.clientX >= right || e.clientY < top || e.clientY >= bottom;
  }
</script>

{#if target}
  <dialog
    class="why-drawer"
    data-testid="why-drawer"
    aria-labelledby={titleId}
    use:ownFocus
    oncancel={(e) => {
      e.preventDefault();
      onclose();
    }}
    onkeydown={(e) => {
      // The browser routes the close request to the top modal. Keep page shortcuts from
      // handling the key that generated it.
      if (e.key === 'Escape') e.stopPropagation();
    }}
    onpointerdown={(e) => {
      backdropPress = e.isPrimary && e.button === 0 && hitBackdrop(e, e.currentTarget);
    }}
    onpointercancel={() => (backdropPress = false)}
    onclick={(e) => {
      const dismiss = backdropPress && e.detail > 0 && hitBackdrop(e, e.currentTarget);
      backdropPress = false;
      if (dismiss) onclose();
    }}
  >
    <div class="drawer-head">
      <div class="head-meta">
        <!-- svelte-ignore a11y_autofocus (initial focus for the proof dialog) -->
        <h2 id={titleId} tabindex="-1" autofocus>
          {#if target.kind === 'triple' || target.kind === 'prior'}
            <Icon name="info" size={15} /> Why is this inferred?
          {:else if target.kind === 'candidate'}
            <Icon name="info" size={15} /> Why would this be inferred?
          {:else if target.kind === 'class'}
            <Icon name="alert" size={15} /> {target.title ?? 'Class justification'}
          {:else if target.kind === 'ontology'}
            <Icon name="info" size={15} /> Why is this inferred?
          {:else}
            <Icon name="merge" size={15} /> Why are these owl:sameAs?
          {/if}
        </h2>
        {#if target.kind === 'triple'}
          <div class="banner-title">
            <span class="badge inferred">{target.badge ?? 'Inferred triple'}</span>
            {#if target.title}<span class="faint small">{target.title}</span>{/if}
          </div>
        {:else if target.kind === 'prior'}
          <div class="banner-title">
            <span class="badge inferred">Lost inference</span>
            <span class="faint small">As derived at commit {target.commit}, before the write</span>
          </div>
        {:else if target.kind === 'class' && target.subtitle}
          <span class="faint small">{target.subtitle}</span>
        {:else if target.kind === 'sameAs'}
          <span class="faint small">Identity equivalence derivation</span>
        {/if}
      </div>
      <button
        type="button"
        class="btn sm icon ghost"
        aria-label={target.kind === 'triple' ? 'Close Why?' : 'Close Why? drawer'}
        title="Close (Escape)"
        onclick={onclose}
      >
        <Icon name="x" size={14} />
      </button>
    </div>
    {#if target.kind === 'triple'}
      <div class="drawer-body">
        <WhyPanel
          {ds}
          triple={target.triple}
          context={target.context}
          {prefixes}
          past={target.past}
          pinnedMaterialization={target.pinnedMaterialization ?? null}
          {onshow}
          {onopen}
          embedded
        />
      </div>
    {:else if target.kind === 'prior'}
      <div class="drawer-body">
        <PriorProof
          {ds}
          triple={target.triple}
          commit={target.commit}
          profile={target.profile}
          {prefixes}
        />
      </div>
    {:else if target.kind === 'candidate'}
      <div class="drawer-body">
        <CandidateProof
          {ds}
          triple={target.triple}
          commit={target.commit}
          facts={target.facts}
          profile={target.profile}
          {prefixes}
        />
      </div>
    {:else if target.kind === 'class'}
      <div class="drawer-target">
        {#if target.finding && target.finding.check !== 'unsatisfiable-class'}
          <span class="badge danger">{target.finding.check}</span>
          <TermView term={target.finding.focus} {prefixes} />
        {:else}
          <span class="badge danger">Unsatisfiable</span>
          {#if onopen}
            <button
              type="button"
              class="iri-btn mono"
              title={target.classIri}
              onclick={() => {
                onopen(target.classIri);
                onclose();
              }}
            >
              {displayIri(target.classIri, prefixes)}
            </button>
          {:else}
            <code class="mono" title={target.classIri}>{displayIri(target.classIri, prefixes)}</code
            >
          {/if}
        {/if}
      </div>
      <div class="drawer-body padded">
        <JustificationPanel
          {ds}
          classIri={target.finding ? undefined : target.classIri}
          finding={target.finding}
          commit={target.commit}
          profile={target.profile}
          inputs={target.inputs}
          scopeNotice={target.scopeNotice}
          stale={target.stale}
          commitsSince={target.commitsSince}
          {prefixes}
          onremove={permitted && writable
            ? (fact) => {
                removal = fact;
              }
            : undefined}
          autoStart
          onopen={onopen
            ? (iri) => {
                onopen(iri);
                onclose();
              }
            : undefined}
        />
      </div>
      {#if removal && permitted && writable}
        <SupportRemovalPreview
          name={source.name}
          source={source.branch}
          commit={target.commit}
          fact={removal}
          initialProfile={target.profile}
          {prefixes}
          onclose={() => (removal = null)}
        />
      {/if}
    {:else if target.kind === 'ontology'}
      {#if ds === target.clause.view.target}
        <KeptSupport clause={target.clause} />
      {:else}
        <p>The selected dataset changed.</p>
      {/if}
    {:else}
      {#if target.cluster && target.cluster.length > 2}
        <div class="cluster-bar" aria-label="Equivalence cluster members">
          <span class="faint small">Cluster ({target.cluster.length} equivalent IRIs):</span>
          <div class="cluster-chips">
            {#each target.cluster as member (member)}
              <button
                type="button"
                class="cluster-chip mono"
                class:active={sameAsPair?.s === member || sameAsPair?.o === member}
                title={member}
                onclick={() => {
                  if (member !== target.subject) {
                    sameAsPair = { s: target.subject, o: member };
                  } else {
                    const other = target.cluster?.find((m) => m !== member);
                    if (other) sameAsPair = { s: member, o: other };
                  }
                }}
              >
                {displayIri(member, prefixes)}
              </button>
            {/each}
          </div>
        </div>
      {/if}
      {#if activeSameAsTriple}
        <div class="drawer-body">
          <WhyPanel
            {ds}
            triple={activeSameAsTriple}
            {prefixes}
            past={target.past}
            pinnedMaterialization={target.pinnedMaterialization ?? null}
            {onshow}
            {onopen}
            embedded
          />
        </div>
      {/if}
    {/if}
  </dialog>
{/if}

<style>
  .why-drawer {
    position: fixed;
    inset: 0 0 0 auto;
    margin: 0;
    padding: 0;
    width: min(560px, 94vw);
    max-width: 100%;
    height: 100dvh;
    max-height: none;
    background: var(--surface);
    color: var(--text);
    border: 0;
    border-left: 1px solid var(--border-strong);
    box-shadow: var(--shadow-overlay);
    flex-direction: column;
    overflow: hidden;
  }
  .why-drawer[open] {
    display: flex;
    animation: slide-in 0.16s ease-out;
  }
  .why-drawer::backdrop {
    background: var(--scrim);
  }
  @media (max-width: 760px) {
    .why-drawer {
      width: 100%;
      border: 0;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .why-drawer[open] {
      animation: none;
    }
  }
  @keyframes slide-in {
    from {
      transform: translateX(28px);
      opacity: 0;
    }
    to {
      transform: translateX(0);
      opacity: 1;
    }
  }
  .banner-title {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .drawer-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 16px 10px;
    border-bottom: 1px solid var(--border);
  }
  .head-meta {
    min-width: 0;
    overflow-wrap: anywhere;
    display: grid;
    gap: 2px;
  }
  .head-meta h2 {
    margin: 0;
    font-size: var(--fs-md);
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }
  .drawer-target {
    overflow-wrap: anywhere;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    padding: 10px 16px;
    background: var(--surface-2);
    border-bottom: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .iri-btn {
    border: 0;
    background: none;
    color: var(--iri);
    cursor: pointer;
    padding: 0;
    text-align: left;
    font-size: var(--fs-sm);
    word-break: break-all;
  }
  .iri-btn:hover {
    text-decoration: underline;
  }
  .cluster-bar {
    padding: 10px 16px;
    border-bottom: 1px solid var(--border);
    background: var(--surface-2);
    display: grid;
    gap: 6px;
  }
  .cluster-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
  }
  .cluster-chip {
    max-width: 100%;
    overflow-wrap: anywhere;
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text-2);
    border-radius: 999px;
    padding: 2px 8px;
    font-size: var(--fs-xs);
    cursor: pointer;
  }
  .cluster-chip.active {
    border-color: var(--bnode);
    color: var(--text);
    background: color-mix(in srgb, var(--bnode) 14%, var(--surface));
  }
  .drawer-body {
    flex: 1 1 0;
    min-height: 0;
    overflow: auto;
    display: flex;
    flex-direction: column;
  }
  .drawer-body.padded {
    padding: 6px 8px;
  }
</style>
