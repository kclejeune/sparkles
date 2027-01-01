<script lang="ts">
  // A model field: a combobox in the WAI-ARIA pattern whose list holds the models the
  // configuration names and those of the catalog (C38 §4.4), each with its limits and
  // capabilities, narrowed by what is typed. Typed text that the list lacks stays as it
  // is, so a model the catalog does not know is entered by its ID.
  import { filterChoices, limitsText, type ModelChoice } from '$lib/api/models';

  let {
    id,
    value,
    choices,
    disabled = false,
    placeholder,
    title,
    invalid = false,
    describedby,
    onchange,
    onenter,
  }: {
    id: string;
    value: string;
    choices: readonly ModelChoice[];
    disabled?: boolean;
    placeholder?: string;
    title?: string;
    invalid?: boolean;
    describedby?: string;
    onchange: (v: string) => void;
    /** Enter without a marked choice; left to the form when absent. */
    onenter?: () => void;
  } = $props();

  let open = $state(false);
  /** Whether the text was typed since the list opened: a value picked before filters nothing. */
  let typed = $state(false);
  let active = $state(-1);
  let box: HTMLDivElement | undefined = $state();

  const list = $derived(open && !disabled ? filterChoices(choices, typed ? value : '') : []);
  const shown = $derived(list.length > 0);

  function show() {
    if (open) return;
    open = true;
    typed = false;
    active = -1;
  }

  function close() {
    open = false;
    active = -1;
  }

  function pick(c: ModelChoice) {
    onchange(c.id);
    close();
  }

  function move(to: number) {
    show();
    active = to;
    queueMicrotask(() =>
      box?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' }),
    );
  }

  function keydown(e: KeyboardEvent) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      move(open ? Math.min(active + 1, list.length - 1) : -1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      move(Math.max(active - 1, -1));
    } else if (e.key === 'Enter' && list[active]) {
      e.preventDefault();
      pick(list[active]);
    } else if (e.key === 'Enter' && onenter) {
      e.preventDefault();
      close();
      onenter();
    } else if (e.key === 'Escape' && shown) {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  }
</script>

<div class="model-picker" bind:this={box}>
  <input
    {id}
    class="input mono"
    role="combobox"
    aria-autocomplete="list"
    aria-expanded={shown}
    aria-controls="{id}-list"
    aria-activedescendant={list[active] ? `${id}-choice-${active}` : undefined}
    aria-invalid={invalid ? 'true' : undefined}
    aria-describedby={describedby}
    autocomplete="off"
    spellcheck="false"
    {value}
    {disabled}
    {placeholder}
    {title}
    onfocus={show}
    onclick={show}
    onblur={close}
    oninput={(e) => {
      open = true;
      typed = true;
      active = -1;
      onchange(e.currentTarget.value);
    }}
    onkeydown={keydown}
  />
  {#if shown}
    <!-- a press keeps the focus in the input, so that its blur does not close the list first -->
    <div
      class="list tw:z-10"
      id="{id}-list"
      role="listbox"
      tabindex="-1"
      aria-label="Suggestions"
      onmousedown={(e) => e.preventDefault()}
    >
      {#each list as c, i (c.id)}
        <div
          role="option"
          tabindex="-1"
          id="{id}-choice-{i}"
          aria-selected={i === active}
          class:active={i === active}
          onclick={() => pick(c)}
          onkeydown={() => {}}
        >
          <span class="mono">{c.id}</span>
          {#if c.model?.status}
            <span class="badge {c.model.status === 'deprecated' ? 'warn' : ''}"
              >{c.model.status}</span
            >
          {/if}
          {#if c.model}
            <span class="facts">
              {[limitsText(c.model), (c.model.capabilities ?? []).join(', ')]
                .filter(Boolean)
                .join(' · ')}
            </span>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>

<style>
  .model-picker {
    position: relative;
    flex: 1 1 0;
    min-width: 0;
  }
  .input {
    width: 100%;
  }
  .list {
    position: absolute;
    left: 0;
    top: calc(100% + 2px);
    width: max(100%, min(420px, 60vw));
    max-height: 280px;
    overflow: auto;
    background: var(--surface);
    border: 1px solid var(--border-strong);
    border-radius: var(--r);
    box-shadow: var(--shadow-pop);
    font-size: var(--fs-sm);
  }
  [role='option'] {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-half) var(--sp-1-5);
    padding: var(--sp-1) var(--sp-2);
    min-height: max(28px, var(--target-size));
    cursor: pointer;
  }
  [role='option'].active,
  [role='option']:hover {
    background: var(--spark-soft);
  }
  .mono {
    overflow-wrap: anywhere;
  }
  .facts {
    flex-basis: 100%;
    font-size: var(--fs-xs);
    color: var(--text-3);
  }
  @media (max-width: 760px) {
    .list {
      width: 100%;
    }
  }
</style>
