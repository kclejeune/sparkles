import { DropdownMenu as DropdownMenuPrimitive } from 'bits-ui';
import CheckboxItem from './dropdown-menu-checkbox-item.svelte';
import Content from './dropdown-menu-content.svelte';
import GroupHeading from './dropdown-menu-group-heading.svelte';
import Item from './dropdown-menu-item.svelte';
import Label from './dropdown-menu-label.svelte';
import RadioItem from './dropdown-menu-radio-item.svelte';
import Separator from './dropdown-menu-separator.svelte';
import Shortcut from './dropdown-menu-shortcut.svelte';
import SubContent from './dropdown-menu-sub-content.svelte';
import SubTrigger from './dropdown-menu-sub-trigger.svelte';
import Trigger from './dropdown-menu-trigger.svelte';

const Root = DropdownMenuPrimitive.Root;
const Group = DropdownMenuPrimitive.Group;
const RadioGroup = DropdownMenuPrimitive.RadioGroup;
const CheckboxGroup = DropdownMenuPrimitive.CheckboxGroup;
const Sub = DropdownMenuPrimitive.Sub;
const Portal = DropdownMenuPrimitive.Portal;

export {
  Root,
  Trigger,
  Content,
  Item,
  CheckboxItem,
  CheckboxGroup,
  RadioGroup,
  RadioItem,
  Label,
  Group,
  GroupHeading,
  Separator,
  Shortcut,
  Sub,
  SubTrigger,
  SubContent,
  Portal,
  //
  Root as DropdownMenu,
  Trigger as DropdownMenuTrigger,
  Content as DropdownMenuContent,
  Item as DropdownMenuItem,
  CheckboxItem as DropdownMenuCheckboxItem,
  CheckboxGroup as DropdownMenuCheckboxGroup,
  RadioGroup as DropdownMenuRadioGroup,
  RadioItem as DropdownMenuRadioItem,
  Label as DropdownMenuLabel,
  Group as DropdownMenuGroup,
  GroupHeading as DropdownMenuGroupHeading,
  Separator as DropdownMenuSeparator,
  Shortcut as DropdownMenuShortcut,
  Sub as DropdownMenuSub,
  SubTrigger as DropdownMenuSubTrigger,
  SubContent as DropdownMenuSubContent,
  Portal as DropdownMenuPortal,
};
