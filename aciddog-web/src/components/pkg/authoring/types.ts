import { Bot, Code2, FileCode2, Settings2, Sparkles } from 'lucide-solid';

import type { PkgDraftItem, PkgDraftItemKind, PkgDraftPackage } from '../../../api/types';

// The item currently open in the workshop editor (a package's skill, agent,
// command, hook or harness-settings entry).
export type ItemSelection = {
  kind: PkgDraftItemKind;
  name: string;
  scope?: string;
  label: string;
};

// The item groups shown on the package overview, in display order.
export const GROUPS: Array<{
  key: keyof PkgDraftPackage;
  kind: PkgDraftItemKind;
  label: string;
  icon: typeof Sparkles;
}> = [
  { key: 'skills', kind: 'skill', label: 'Skills', icon: Sparkles },
  { key: 'agents', kind: 'agent', label: 'Agents', icon: Bot },
  { key: 'commands', kind: 'command', label: 'Commands', icon: Code2 },
  { key: 'hooks', kind: 'hook', label: 'Hooks', icon: FileCode2 },
  { key: 'settings', kind: 'settings', label: 'Settings', icon: Settings2 },
];

export function itemSelection(kind: PkgDraftItemKind, item: PkgDraftItem): ItemSelection {
  const name = kind === 'settings' ? item.harness! : item.name!;
  return {
    kind,
    name,
    scope: kind === 'settings' ? (item.scope ?? 'any') : undefined,
    label: kind === 'settings' ? `${name} · ${item.scope ?? 'any'}` : name,
  };
}
