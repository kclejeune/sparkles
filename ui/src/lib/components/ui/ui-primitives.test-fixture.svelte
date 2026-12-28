<script lang="ts">
  import { Badge } from './badge';
  import { Button } from './button';
  import * as Command from './command';
  import * as Dialog from './dialog';
  import * as DropdownMenu from './dropdown-menu';
  import * as Popover from './popover';
  import * as Select from './select';
  import { Separator } from './separator';
  import * as Sheet from './sheet';
  import * as Tabs from './tabs';
  import * as Tooltip from './tooltip';

  let {
    onaction = () => {},
  }: {
    onaction?: (name: string) => void;
  } = $props();

  let dialogOpen = $state(false);
  let readonlyDialogOpen = $state(false);
  let tabbedDialogOpen = $state(false);
  let tabbedDialogTab = $state('second');
  let sheetOpen = $state(false);
  let bottomSheetOpen = $state(false);
  let formDialogOpen = $state(false);
  let formSheetOpen = $state(false);
  let menuOpen = $state(false);
  let menuChecked = $state(false);
  let menuRadio = $state('turtle');
  let selectValue = $state('sparql');
  let selectOpen = $state(false);
  let tabValue = $state('overview');
  let commandDialogOpen = $state(false);
  let popoverOpen = $state(false);
  let tooltipOpen = $state(false);
</script>

<div class="fixture-root">
  <!-- Button -->
  <Button variant="default" data-testid="btn-primary" onclick={() => onaction('primary')}>
    Run query
  </Button>
  <Button variant="destructive" size="sm" data-testid="btn-danger">Delete</Button>
  <Button variant="link" href="/ui/datasets" data-testid="btn-link">Datasets</Button>
  <Button variant="secondary" href="/ui/disabled" disabled data-testid="btn-disabled-link">
    Disabled Link
  </Button>

  <!-- Badge & Separator -->
  <Badge variant="spark" data-testid="badge-spark">42</Badge>
  <Badge variant="inferred" href="/ui/inferred" data-testid="badge-link">Inferred</Badge>
  <Separator data-testid="sep-h" />
  <Separator orientation="vertical" data-testid="sep-v" />

  <!-- Dialog with input (must focus input, never Close) -->
  <Dialog.Root bind:open={dialogOpen}>
    <Dialog.Trigger data-testid="dialog-trigger">Open dialog</Dialog.Trigger>
    <Dialog.Content data-testid="dialog-content">
      <Dialog.Header>
        <Dialog.Title>Create dataset</Dialog.Title>
        <Dialog.Description>Enter a short identifier.</Dialog.Description>
      </Dialog.Header>
      <input type="text" data-testid="dialog-input" aria-label="Dataset name" />
      <Dialog.Footer>
        <Dialog.Close data-testid="dialog-cancel">Cancel</Dialog.Close>
        <Button variant="default" onclick={() => onaction('dialog-save')}>Save</Button>
      </Dialog.Footer>
    </Dialog.Content>
  </Dialog.Root>

  <!-- Read-only Dialog whose only button is the built-in Close (must focus content, never Close) -->
  <Dialog.Root bind:open={readonlyDialogOpen}>
    <Dialog.Trigger data-testid="readonly-dialog-trigger">Open info</Dialog.Trigger>
    <Dialog.Content data-testid="readonly-dialog-content">
      <Dialog.Header>
        <Dialog.Title>Read-only notice</Dialog.Title>
        <Dialog.Description>No interactive fields in this dialog.</Dialog.Description>
      </Dialog.Header>
      <p>Static details only.</p>
    </Dialog.Content>
  </Dialog.Root>

  <!-- Dialog containing Tabs with a non-first active tab (must not activate unselected first tab) -->
  <Dialog.Root bind:open={tabbedDialogOpen}>
    <Dialog.Trigger data-testid="tabbed-dialog-trigger">Open tabbed dialog</Dialog.Trigger>
    <Dialog.Content data-testid="tabbed-dialog-content">
      <Dialog.Header>
        <Dialog.Title>Tabbed settings</Dialog.Title>
      </Dialog.Header>
      <Tabs.Root bind:value={tabbedDialogTab} data-testid="dialog-tabs">
        <Tabs.List>
          <Tabs.Trigger value="first" data-testid="dialog-tab-first">First</Tabs.Trigger>
          <Tabs.Trigger value="second" data-testid="dialog-tab-second">Second</Tabs.Trigger>
        </Tabs.List>
        <Tabs.Content value="first" data-testid="dialog-panel-first">First panel</Tabs.Content>
        <Tabs.Content value="second" data-testid="dialog-panel-second">Second panel</Tabs.Content>
      </Tabs.Root>
    </Dialog.Content>
  </Dialog.Root>

  <!-- Form hosting Dialog and Sheet Triggers/Close buttons (must default to type="button") -->
  <form
    data-testid="trigger-guard-form"
    onsubmit={(e) => {
      e.preventDefault();
      onaction('form-submit');
    }}
  >
    <Dialog.Root bind:open={formDialogOpen}>
      <Dialog.Trigger data-testid="form-dialog-trigger">Form dialog</Dialog.Trigger>
      <Dialog.Trigger type="submit" data-testid="form-dialog-submit-trigger">
        Explicit submit dialog
      </Dialog.Trigger>
      <Dialog.Content data-testid="form-dialog-content">
        <Dialog.Title>Inside form</Dialog.Title>
        <Dialog.Close data-testid="form-dialog-close">Cancel</Dialog.Close>
        <Dialog.Close type="submit" data-testid="form-dialog-submit-close">
          Submit & close
        </Dialog.Close>
      </Dialog.Content>
    </Dialog.Root>

    <Sheet.Root bind:open={formSheetOpen}>
      <Sheet.Trigger data-testid="form-sheet-trigger">Form sheet</Sheet.Trigger>
      <Sheet.Trigger type="submit" data-testid="form-sheet-submit-trigger">
        Explicit submit sheet
      </Sheet.Trigger>
      <Sheet.Content data-testid="form-sheet-content">
        <Sheet.Title>Sheet inside form</Sheet.Title>
        <Sheet.Close data-testid="form-sheet-close">Cancel sheet</Sheet.Close>
        <Sheet.Close type="submit" data-testid="form-sheet-submit-close">
          Submit sheet close
        </Sheet.Close>
      </Sheet.Content>
    </Sheet.Root>
  </form>

  <!-- Side Sheet -->
  <Sheet.Root bind:open={sheetOpen}>
    <Sheet.Trigger data-testid="sheet-trigger">Open side sheet</Sheet.Trigger>
    <Sheet.Content side="right" data-testid="sheet-content">
      <Sheet.Header>
        <Sheet.Title>Edit class</Sheet.Title>
        <Sheet.Description>Ontology inspector</Sheet.Description>
      </Sheet.Header>
      <div class="tw:flex-1 tw:overflow-auto tw:p-sp-4">
        <input type="text" data-testid="sheet-input" aria-label="Class label" />
      </div>
      <Sheet.Footer>
        <Button variant="default">Apply</Button>
      </Sheet.Footer>
    </Sheet.Content>
  </Sheet.Root>

  <!-- Bottom Sheet (mobile Ontology/Shapes drawer) -->
  <Sheet.Root bind:open={bottomSheetOpen}>
    <Sheet.Trigger data-testid="bottom-sheet-trigger">Open bottom sheet</Sheet.Trigger>
    <Sheet.Content side="bottom" data-testid="bottom-sheet-content">
      <Sheet.Header>
        <Sheet.Title>Shape constraint</Sheet.Title>
      </Sheet.Header>
      <div class="tw:flex-1 tw:overflow-auto tw:p-sp-4">
        <p>Compact mobile editor body.</p>
      </div>
    </Sheet.Content>
  </Sheet.Root>

  <!-- DropdownMenu -->
  <DropdownMenu.Root bind:open={menuOpen}>
    <DropdownMenu.Trigger data-testid="menu-trigger">Actions</DropdownMenu.Trigger>
    <DropdownMenu.Content data-testid="menu-content">
      <DropdownMenu.Label>Dataset</DropdownMenu.Label>
      <DropdownMenu.Item data-testid="menu-item-rename" onSelect={() => onaction('rename')}>
        Rename
        <DropdownMenu.Shortcut>R</DropdownMenu.Shortcut>
      </DropdownMenu.Item>
      <DropdownMenu.Item
        variant="destructive"
        data-testid="menu-item-delete"
        onSelect={() => onaction('delete')}
      >
        Delete
      </DropdownMenu.Item>
      <DropdownMenu.Separator />
      <DropdownMenu.CheckboxItem bind:checked={menuChecked} data-testid="menu-check">
        Show inferred
      </DropdownMenu.CheckboxItem>
      <DropdownMenu.RadioGroup bind:value={menuRadio}>
        <DropdownMenu.RadioItem value="turtle" data-testid="menu-radio-turtle">
          Turtle
        </DropdownMenu.RadioItem>
        <DropdownMenu.RadioItem value="trig" data-testid="menu-radio-trig">
          TriG
        </DropdownMenu.RadioItem>
      </DropdownMenu.RadioGroup>
    </DropdownMenu.Content>
  </DropdownMenu.Root>

  <!-- Select -->
  <Select.Root type="single" bind:value={selectValue} bind:open={selectOpen}>
    <Select.Trigger data-testid="select-trigger" aria-label="Query language">
      {selectValue}
    </Select.Trigger>
    <Select.Content data-testid="select-content">
      <Select.Group>
        <Select.GroupHeading>Languages</Select.GroupHeading>
        <Select.Item value="sparql" label="SPARQL" data-testid="select-opt-sparql">
          SPARQL
        </Select.Item>
        <Select.Item value="graphql" label="GraphQL" data-testid="select-opt-graphql">
          GraphQL
        </Select.Item>
        <Select.Item value="cypher" label="Cypher" data-testid="select-opt-cypher">
          Cypher
        </Select.Item>
      </Select.Group>
    </Select.Content>
  </Select.Root>

  <!-- Tabs -->
  <Tabs.Root bind:value={tabValue} data-testid="tabs-root">
    <Tabs.List data-testid="tabs-list">
      <Tabs.Trigger value="overview" data-testid="tab-overview">Overview</Tabs.Trigger>
      <Tabs.Trigger value="graphs" data-testid="tab-graphs">Graphs</Tabs.Trigger>
      <Tabs.Trigger value="settings" data-testid="tab-settings">Settings</Tabs.Trigger>
    </Tabs.List>
    <Tabs.Content value="overview" data-testid="panel-overview">Overview body</Tabs.Content>
    <Tabs.Content value="graphs" data-testid="panel-graphs">Graphs body</Tabs.Content>
    <Tabs.Content value="settings" data-testid="panel-settings">Settings body</Tabs.Content>
  </Tabs.Root>

  <!-- Inline Command -->
  <Command.Root data-testid="inline-command">
    <Command.Input placeholder="Filter commands..." data-testid="inline-command-input" />
    <Command.List data-testid="inline-command-list">
      <Command.Empty data-testid="inline-command-empty">No commands found.</Command.Empty>
      <Command.Group heading="Workspace" data-testid="cmd-group-workspace">
        <Command.Item
          value="Open Query Workbench"
          data-testid="cmd-query"
          onSelect={() => onaction('cmd-query')}
        >
          Open Query Workbench
          <Command.Shortcut>G Q</Command.Shortcut>
        </Command.Item>
        <Command.Item
          value="Explore Knowledge Graph"
          data-testid="cmd-explore"
          onSelect={() => onaction('cmd-explore')}
        >
          Explore Knowledge Graph
        </Command.Item>
      </Command.Group>
      <Command.Group heading="Datasets" data-testid="cmd-group-datasets">
        <Command.Item
          value="Graph"
          data-testid="cmd-graph-exact"
          onSelect={() => onaction('cmd-graph-exact')}
        >
          Graph
        </Command.Item>
      </Command.Group>
    </Command.List>
  </Command.Root>

  <!-- Command Dialog (Ctrl+K launcher primitive) -->
  <Button
    variant="secondary"
    data-testid="command-dialog-trigger"
    onclick={() => (commandDialogOpen = true)}
  >
    Command palette
  </Button>
  <Command.Dialog bind:open={commandDialogOpen}>
    <Command.Input placeholder="Jump to..." data-testid="cmd-dialog-input" />
    <Command.List>
      <Command.Empty>Nothing matches.</Command.Empty>
      <Command.Group heading="Actions">
        <Command.Item value="Switch dataset" onSelect={() => onaction('switch-dataset')}>
          Switch dataset
        </Command.Item>
      </Command.Group>
    </Command.List>
  </Command.Dialog>

  <!-- Popover -->
  <Popover.Root bind:open={popoverOpen}>
    <Popover.Trigger data-testid="popover-trigger">Info popover</Popover.Trigger>
    <Popover.Content data-testid="popover-content">
      <p>Popover body content</p>
      <Popover.Close data-testid="popover-close">Done</Popover.Close>
    </Popover.Content>
  </Popover.Root>

  <!-- Tooltip -->
  <Tooltip.Provider delayDuration={0}>
    <Tooltip.Root bind:open={tooltipOpen}>
      <Tooltip.Trigger data-testid="tooltip-trigger">Hover me</Tooltip.Trigger>
      <Tooltip.Content data-testid="tooltip-content">Keyboard shortcut hint</Tooltip.Content>
    </Tooltip.Root>
  </Tooltip.Provider>
</div>
