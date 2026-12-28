<script lang="ts">
  import { iriForm } from '$lib/iri-form.svelte';
  import { languageOrder, type EntityDisplay } from '$lib/rendering';
  import { Button } from './ui/button';
  import * as Dialog from './ui/dialog';

  let {
    open = $bindable(false),
    returnFocusTo,
  }: {
    open?: boolean;
    returnFocusTo?: HTMLElement | null;
  } = $props();

  let mode = $state<EntityDisplay>('label');
  let languages = $state('');
  const parsed = $derived(languageOrder(languages));

  $effect(() => {
    if (open) {
      mode = iriForm.mode;
      languages = iriForm.languageText;
    }
  });

  function apply() {
    if (!parsed) return;
    iriForm.update(mode, parsed);
    open = false;
  }

  function handleCloseAutoFocus(event: Event) {
    if (returnFocusTo?.isConnected) {
      event.preventDefault();
      returnFocusTo.focus();
    }
  }
</script>

<Dialog.Root bind:open>
  <Dialog.Content
    aria-label="Rendering preferences"
    class="tw:max-w-[min(440px,calc(100vw-2*var(--sp-4)))]"
    onCloseAutoFocus={handleCloseAutoFocus}
  >
    <Dialog.Header class="tw:pr-sp-8">
      <Dialog.Title>Rendering preferences</Dialog.Title>
      <Dialog.Description>
        Choose how entity names and preferred languages are rendered in this browser.
      </Dialog.Description>
    </Dialog.Header>

    <form
      id="rendering-prefs"
      class="tw:grid tw:gap-sp-3"
      onsubmit={(e) => {
        e.preventDefault();
        apply();
      }}
    >
      <label class="field">
        Show entities by
        <select class="select" bind:value={mode} aria-label="Show entities by">
          <option value="label">Label</option>
          <option value="prefixed">Prefixed name</option>
          <option value="iri">Full IRI</option>
        </select>
      </label>

      <label class="field">
        Language order
        <input
          class="input"
          bind:value={languages}
          aria-label="Language order"
          placeholder="fr, en"
          aria-invalid={!parsed}
          aria-describedby="render-language-help"
        />
        <span id="render-language-help" class="tw:text-sm tw:font-normal tw:text-faint">
          Comma-separated language tags, most preferred first. Leave empty to use the browser's
          languages. Labels fall back to untagged values, English, then another language.
        </span>
      </label>

      {#if !parsed}
        <p class="tw:m-0 tw:text-sm tw:text-danger" role="alert">
          Enter language tags such as fr, en-GB.
        </p>
      {/if}

      <p class="tw:m-0 tw:text-sm tw:font-normal tw:text-faint">
        Missing labels use a prefixed name, or the full IRI when no prefix matches. These
        preferences are saved in this browser.
      </p>
    </form>

    <Dialog.Footer>
      <Button variant="outline" size="sm" onclick={() => (open = false)}>Cancel</Button>
      <Button variant="default" size="sm" type="submit" form="rendering-prefs" disabled={!parsed}>
        Apply
      </Button>
    </Dialog.Footer>
  </Dialog.Content>
</Dialog.Root>
