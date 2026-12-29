<script lang="ts">
  // Unified Display menu (P1-12): consolidates entity name rendering (Labels / Prefixed / Full IRIs),
  // Raw RDF mode, language preferences, theme (System / Light / Dark), and density (Comfortable / Compact)
  // into one accessible shadcn-svelte DropdownMenu.
  import { app, type Density, type Theme } from '$lib/app.svelte';
  import { iriForm } from '$lib/iri-form.svelte';
  import type { EntityDisplay } from '$lib/rendering';
  import { shortcutsSheet } from '$lib/shortcuts.svelte';
  import Icon from './Icon.svelte';
  import RenderingPreferences from './RenderingPreferences.svelte';
  import * as DropdownMenu from './ui/dropdown-menu';
  import { Kbd } from './ui/kbd';

  let {
    align = 'end',
  }: {
    align?: 'start' | 'center' | 'end';
  } = $props();

  let menuOpen = $state(false);
  let prefsOpen = $state(false);
  let triggerRef = $state<HTMLButtonElement | null>(null);

  const languageSummary = $derived(iriForm.languageText || 'Auto');

  function setEntityDisplay(value: string) {
    if (value === 'label' || value === 'prefixed' || value === 'iri') {
      iriForm.update(value as EntityDisplay);
    }
  }

  function setTheme(value: string) {
    if (value === 'system' || value === 'light' || value === 'dark') {
      app.setTheme(value as Theme);
    }
  }

  function setDensity(value: string) {
    if (value === 'comfortable' || value === 'compact') {
      app.setDensity(value as Density);
    }
  }
</script>

<DropdownMenu.Root bind:open={menuOpen}>
  <DropdownMenu.Trigger
    bind:ref={triggerRef}
    data-testid="display-menu-trigger"
    aria-label="Display"
    title="Display settings (names, theme, density)"
    class="tw:inline-flex tw:h-ctl-sm tw:min-h-target tw:cursor-pointer tw:items-center tw:gap-sp-1-5 tw:rounded-md tw:border tw:border-transparent tw:bg-transparent tw:px-sp-2 tw:text-sm tw:font-medium tw:text-muted-foreground tw:transition-colors tw:hover:bg-hover tw:hover:text-foreground tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-ring tw:data-[state=open]:bg-hover tw:data-[state=open]:text-foreground"
  >
    <Icon name="sliders" size={14} />
    <span>Display</span>
    <Icon name="chevronDown" size={12} class="tw:text-faint" />
  </DropdownMenu.Trigger>

  <!-- Every setting shows at once: the menu is as tall as the window allows, and scrolls only
       when the window is shorter than its items. -->
  <DropdownMenu.Content
    {align}
    collisionPadding={8}
    data-testid="display-menu-content"
    class="tw:max-h-(--bits-dropdown-menu-content-available-height) tw:w-56 tw:pb-sp-2"
  >
    <DropdownMenu.Group>
      <DropdownMenu.GroupHeading>Entity names</DropdownMenu.GroupHeading>
      <DropdownMenu.RadioGroup value={iriForm.mode} onValueChange={setEntityDisplay}>
        <DropdownMenu.RadioItem
          value="label"
          data-testid="display-names-label"
          disabled={iriForm.raw}
        >
          <span>Labels</span>
        </DropdownMenu.RadioItem>
        <DropdownMenu.RadioItem
          value="prefixed"
          data-testid="display-names-prefixed"
          disabled={iriForm.raw}
        >
          <span>Prefixed names</span>
        </DropdownMenu.RadioItem>
        <DropdownMenu.RadioItem value="iri" data-testid="display-names-iri" disabled={iriForm.raw}>
          <span>Full IRIs</span>
        </DropdownMenu.RadioItem>
      </DropdownMenu.RadioGroup>
      <DropdownMenu.CheckboxItem
        checked={iriForm.raw}
        onCheckedChange={(checked) => iriForm.setRaw(Boolean(checked))}
        data-testid="display-raw-rdf"
        title={iriForm.raw
          ? 'Values are shown in exact RDF syntax. Show them for reading instead.'
          : 'Show values in exact RDF syntax, with datatypes and full IRIs.'}
      >
        <span>Raw RDF</span>
      </DropdownMenu.CheckboxItem>
    </DropdownMenu.Group>

    <DropdownMenu.Separator />

    <DropdownMenu.Group>
      <DropdownMenu.GroupHeading>Theme</DropdownMenu.GroupHeading>
      <DropdownMenu.RadioGroup value={app.theme} onValueChange={setTheme}>
        <DropdownMenu.RadioItem value="system" data-testid="display-theme-system">
          <Icon name="monitor" size={13} class="tw:text-muted-foreground" />
          <span>System</span>
        </DropdownMenu.RadioItem>
        <DropdownMenu.RadioItem value="light" data-testid="display-theme-light">
          <Icon name="sun" size={13} class="tw:text-muted-foreground" />
          <span>Light</span>
        </DropdownMenu.RadioItem>
        <DropdownMenu.RadioItem value="dark" data-testid="display-theme-dark">
          <Icon name="moon" size={13} class="tw:text-muted-foreground" />
          <span>Dark</span>
        </DropdownMenu.RadioItem>
      </DropdownMenu.RadioGroup>
    </DropdownMenu.Group>

    <DropdownMenu.Separator />

    <DropdownMenu.Group>
      <DropdownMenu.GroupHeading>Density</DropdownMenu.GroupHeading>
      <DropdownMenu.RadioGroup value={app.density} onValueChange={setDensity}>
        <DropdownMenu.RadioItem value="comfortable" data-testid="display-density-comfortable">
          <span>Comfortable</span>
        </DropdownMenu.RadioItem>
        <DropdownMenu.RadioItem value="compact" data-testid="display-density-compact">
          <span>Compact</span>
        </DropdownMenu.RadioItem>
      </DropdownMenu.RadioGroup>
    </DropdownMenu.Group>

    <DropdownMenu.Separator />

    <DropdownMenu.Item
      data-testid="display-rendering-prefs"
      onSelect={() => {
        prefsOpen = true;
      }}
    >
      <span>Languages &amp; rendering…</span>
      <span class="tw:ml-auto tw:max-w-[7rem] tw:truncate tw:text-xs tw:text-faint"
        >{languageSummary}</span
      >
    </DropdownMenu.Item>

    <DropdownMenu.Item
      data-testid="display-shortcuts"
      onSelect={() => {
        shortcutsSheet.show(triggerRef);
      }}
    >
      <span>Keyboard shortcuts</span>
      <DropdownMenu.Shortcut>
        <Kbd binding="global.shortcuts" size="xs" />
      </DropdownMenu.Shortcut>
    </DropdownMenu.Item>
  </DropdownMenu.Content>
</DropdownMenu.Root>

<RenderingPreferences bind:open={prefsOpen} returnFocusTo={triggerRef} />
