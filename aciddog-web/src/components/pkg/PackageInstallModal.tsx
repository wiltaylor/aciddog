import { createEffect, createSignal, For, onMount, Show } from 'solid-js';
import { Bot, Download, FolderKanban, Globe2, KeyRound } from 'lucide-solid';

import { Button } from '@forge/ui';
import { pkgHarnesses, submanAccounts } from '../../api/client';
import {
  PKG_SUB_HARNESSES,
  PKG_SUB_PROVIDER,
  type AvailablePackage,
  type HarnessStatus,
  type SubmanAccount,
  type Workspace,
} from '../../api/types';

export type PackageInstallChoice =
  | { kind: 'global' }
  | { kind: 'harness'; harness: string }
  | { kind: 'workspace'; workspaceId: string; into?: string }
  | { kind: 'subscription'; harness: string; account: string };

const TARGETS = [
  {
    kind: 'global' as const,
    label: 'Global',
    description: 'Your home directory, deployed to every compatible harness.',
    icon: Globe2,
  },
  {
    kind: 'harness' as const,
    label: 'Harness',
    description: 'Global install, deployed to one selected harness only.',
    icon: Bot,
  },
  {
    kind: 'workspace' as const,
    label: 'Workspace',
    description: 'Declare it in a workspace and keep that workspace converged.',
    icon: FolderKanban,
  },
  {
    kind: 'subscription' as const,
    label: 'Subscription',
    description: 'Install into one harness account’s isolated overlay.',
    icon: KeyRound,
  },
];

export default function PackageInstallModal(props: {
  pkg: AvailablePackage;
  workspaces: Workspace[];
  activeWorkspaceId?: string | null;
  onClose: () => void;
  onInstall: (choice: PackageInstallChoice) => Promise<boolean>;
}) {
  const [kind, setKind] = createSignal<PackageInstallChoice['kind']>('global');
  const [harnesses, setHarnesses] = createSignal<HarnessStatus[]>([]);
  const [accounts, setAccounts] = createSignal<SubmanAccount[]>([]);
  const [harness, setHarness] = createSignal('');
  const [workspaceId, setWorkspaceId] = createSignal('');
  const [workspaceRepo, setWorkspaceRepo] = createSignal('');
  const [subHarness, setSubHarness] = createSignal<string>('claude');
  const [subAccount, setSubAccount] = createSignal('');
  const [busy, setBusy] = createSignal(false);

  const detectedHarnesses = () => harnesses().filter((row) => row.detected);
  const workspace = () => props.workspaces.find((row) => row.id === workspaceId());
  const subAccounts = () =>
    accounts().filter((account) => account.provider === PKG_SUB_PROVIDER[subHarness()]);

  onMount(() => {
    setWorkspaceId(props.activeWorkspaceId ?? props.workspaces[0]?.id ?? '');
    void Promise.all([pkgHarnesses(), submanAccounts()])
      .then(([harnessRows, accountRows]) => {
        setHarnesses(harnessRows);
        setHarness(harnessRows.find((row) => row.detected)?.harness ?? '');
        setAccounts(accountRows);
      })
      .catch(() => {
        setHarnesses([]);
        setAccounts([]);
      });
  });

  createEffect(() => {
    const names = subAccounts().map((account) => account.name);
    if (!names.includes(subAccount())) setSubAccount(names[0] ?? '');
  });

  const valid = () => {
    switch (kind()) {
      case 'global':
        return true;
      case 'harness':
        return !!harness();
      case 'workspace':
        return !!workspaceId();
      case 'subscription':
        return !!subHarness() && !!subAccount();
    }
  };

  async function submit() {
    if (!valid() || busy()) return;
    let choice: PackageInstallChoice;
    switch (kind()) {
      case 'global':
        choice = { kind: 'global' };
        break;
      case 'harness':
        choice = { kind: 'harness', harness: harness() };
        break;
      case 'workspace':
        choice = {
          kind: 'workspace',
          workspaceId: workspaceId(),
          ...(workspaceRepo() ? { into: workspaceRepo() } : {}),
        };
        break;
      case 'subscription':
        choice = {
          kind: 'subscription',
          harness: subHarness(),
          account: subAccount(),
        };
        break;
    }
    setBusy(true);
    try {
      if (await props.onInstall(choice)) props.onClose();
    } finally {
      setBusy(false);
    }
  }

  return (
    <div class="taskman-modal-backdrop" onClick={() => !busy() && props.onClose()}>
      <div class="taskman-modal pkg-install-modal" onClick={(event) => event.stopPropagation()}>
        <div class="pkg-modal-kicker">INSTALL DESTINATION</div>
        <h2>{props.pkg.name}</h2>
        <p class="sub">
          Choose where the package belongs. You can install it into other targets later.
        </p>

        <div class="pkg-install-targets" role="radiogroup" aria-label="Installation target">
          <For each={TARGETS}>
            {(target) => {
              const Icon = target.icon;
              return (
                <button
                  type="button"
                  role="radio"
                  aria-checked={kind() === target.kind}
                  classList={{ 'is-active': kind() === target.kind }}
                  onClick={() => setKind(target.kind)}
                >
                  <span class="pkg-install-target-icon">
                    <Icon size={18} />
                  </span>
                  <strong>{target.label}</strong>
                  <small>{target.description}</small>
                </button>
              );
            }}
          </For>
        </div>

        <div class="pkg-install-options">
          <Show when={kind() === 'global'}>
            <div class="pkg-install-summary">
              <Globe2 size={16} />
              <span>
                Install globally and deploy every component to each compatible detected harness.
              </span>
            </div>
          </Show>

          <Show when={kind() === 'harness'}>
            <label class="pkg-promote-field">
              Harness
              <select value={harness()} onInput={(event) => setHarness(event.currentTarget.value)}>
                <Show when={detectedHarnesses().length === 0}>
                  <option value="">No harnesses detected</option>
                </Show>
                <For each={detectedHarnesses()}>
                  {(row) => <option value={row.harness}>{row.harness}</option>}
                </For>
              </select>
            </label>
            <p class="pkg-install-hint">
              The package is stored globally, but only this harness receives its files and settings.
            </p>
          </Show>

          <Show when={kind() === 'workspace'}>
            <div class="pkg-form-grid">
              <label class="pkg-promote-field">
                Workspace
                <select
                  value={workspaceId()}
                  onInput={(event) => {
                    setWorkspaceId(event.currentTarget.value);
                    setWorkspaceRepo('');
                  }}
                >
                  <Show when={props.workspaces.length === 0}>
                    <option value="">No workspaces available</option>
                  </Show>
                  <For each={props.workspaces}>
                    {(row) => <option value={row.id}>{row.name}</option>}
                  </For>
                </select>
              </label>
              <label class="pkg-promote-field">
                Deploy root
                <select
                  value={workspaceRepo()}
                  onInput={(event) => setWorkspaceRepo(event.currentTarget.value)}
                >
                  <option value="">Workspace root</option>
                  <For each={workspace()?.repos ?? []}>
                    {(repo) => <option value={repo.name}>Repository · {repo.name}</option>}
                  </For>
                </select>
              </label>
            </div>
            <p class="pkg-install-hint">
              This adds the package to workspace.wcl and automatically keeps the selected root in
              sync.
            </p>
          </Show>

          <Show when={kind() === 'subscription'}>
            <div class="pkg-form-grid">
              <label class="pkg-promote-field">
                Harness
                <select
                  value={subHarness()}
                  onInput={(event) => setSubHarness(event.currentTarget.value)}
                >
                  <For each={[...PKG_SUB_HARNESSES]}>
                    {(name) => <option value={name}>{name}</option>}
                  </For>
                </select>
              </label>
              <label class="pkg-promote-field">
                Account
                <select
                  value={subAccount()}
                  disabled={subAccounts().length === 0}
                  onInput={(event) => setSubAccount(event.currentTarget.value)}
                >
                  <Show when={subAccounts().length === 0}>
                    <option value="">No {PKG_SUB_PROVIDER[subHarness()]} accounts</option>
                  </Show>
                  <For each={subAccounts()}>
                    {(account) => <option value={account.name}>{account.name}</option>}
                  </For>
                </select>
              </label>
            </div>
            <p class="pkg-install-hint">
              Subscription installs are isolated to this harness and account pair.
            </p>
          </Show>
        </div>

        <div class="taskman-modal-actions">
          <Button variant="ghost" disabled={busy()} onClick={() => props.onClose()}>
            Cancel
          </Button>
          <Button icon={Download} disabled={!valid() || busy()} onClick={() => void submit()}>
            {busy()
              ? 'Installing…'
              : `Install to ${TARGETS.find((row) => row.kind === kind())?.label}`}
          </Button>
        </div>
      </div>
    </div>
  );
}
