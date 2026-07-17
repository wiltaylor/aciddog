import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { Workspace } from '../api/types';
import type { SessionStore } from '../state/session';

const api = vi.hoisted(() => ({
  pkgAvailable: vi.fn(),
  wsPackageAdd: vi.fn(),
  wsPackageRemove: vi.fn(),
  wsPackagesSync: vi.fn(),
}));

vi.mock('../api/client', () => api);

import WorkspacePackagesSection from './WorkspacePackagesSection';

let dispose: (() => void) | undefined;

function workspace(overrides: Partial<Workspace> = {}): Workspace {
  return {
    id: 'ws-1',
    number: 1,
    name: 'Main',
    root: '/work/main',
    repos: [{ name: 'app', url: 'https://example.com/app.git' }],
    packages: [],
    tests: [],
    benchmarks: [],
    crons: [],
    leaders: [],
    ...overrides,
  };
}

function mount(value: Workspace) {
  const host = document.createElement('div');
  document.body.append(host);
  const notify = vi.fn();
  const refresh = vi.fn().mockResolvedValue(undefined);
  const session = { refresh } as unknown as SessionStore;
  dispose = render(
    () => <WorkspacePackagesSection session={session} workspace={value} notify={notify} />,
    host,
  );
  return { host, notify, refresh };
}

function select(host: HTMLElement, label: string, value: string) {
  const element = host.querySelector<HTMLSelectElement>(`select[aria-label="${label}"]`)!;
  element.value = value;
  element.dispatchEvent(new InputEvent('input', { bubbles: true }));
}

function button(host: HTMLElement, label: string) {
  return [...host.querySelectorAll<HTMLButtonElement>('button')].find(
    (element) => element.textContent?.trim() === label,
  )!;
}

beforeEach(() => {
  api.pkgAvailable.mockResolvedValue([
    { repo: 'core', name: 'base-settings', external: false },
    { repo: 'tools', name: 'agent-kit', external: true },
  ]);
  api.wsPackageAdd.mockResolvedValue({ output: '' });
  api.wsPackageRemove.mockResolvedValue({ output: '' });
  api.wsPackagesSync.mockResolvedValue({ output: '' });
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
  vi.clearAllMocks();
});

describe('WorkspacePackagesSection', () => {
  it('searches the repository catalog instead of filtering installed packages', async () => {
    api.pkgAvailable.mockImplementation((term?: string) =>
      Promise.resolve(
        term
          ? [{ repo: 'tools', name: 'agent-kit', external: true }]
          : [
              { repo: 'core', name: 'base-settings', external: false },
              { repo: 'tools', name: 'agent-kit', external: true },
            ],
      ),
    );
    const { host } = mount(workspace());
    await vi.waitFor(() => expect(api.pkgAvailable).toHaveBeenCalledWith(undefined));

    const search = host.querySelector<HTMLInputElement>(
      'input[aria-label="Search package catalog"]',
    )!;
    search.value = 'agent';
    search.dispatchEvent(new InputEvent('input', { bubbles: true }));

    await vi.waitFor(() => expect(api.pkgAvailable).toHaveBeenCalledWith('agent'));
    await vi.waitFor(() =>
      expect(host.querySelector('option[value="tools/agent-kit"]')).not.toBeNull(),
    );
    expect(host.querySelector('option[value="core/base-settings"]')).toBeNull();
  });

  it('installs a catalog package into a repository and its worktrees', async () => {
    const { host, notify, refresh } = mount(workspace());
    await vi.waitFor(() => expect(api.pkgAvailable).toHaveBeenCalledOnce());
    await vi.waitFor(() =>
      expect(host.querySelector('option[value="core/base-settings"]')).not.toBeNull(),
    );

    select(host, 'Package', 'core/base-settings');
    select(host, 'Install destination', 'app');
    button(host, 'Install').click();

    await vi.waitFor(() =>
      expect(api.wsPackageAdd).toHaveBeenCalledWith('ws-1', {
        name: 'base-settings',
        repo: 'core',
        into: 'app',
        worktrees: true,
        git_exclude: true,
      }),
    );
    expect(refresh).toHaveBeenCalledOnce();
    expect(notify).toHaveBeenCalledWith('success', 'Installed base-settings in app');
  });

  it('converts a repository package to workspace-wide without duplicating it', async () => {
    const value = workspace({
      packages: [
        {
          name: 'base-settings',
          repo: 'core',
          version: '1.2.3',
          into: 'app',
          worktrees: true,
          git_exclude: true,
        },
      ],
    });
    const { host, notify } = mount(value);

    select(host, 'Destination for base-settings', '');

    await vi.waitFor(() =>
      expect(api.wsPackageAdd).toHaveBeenCalledWith('ws-1', {
        name: 'base-settings',
        repo: 'core',
        version: '1.2.3',
        worktrees: true,
        git_exclude: true,
      }),
    );
    expect(notify).toHaveBeenCalledWith('success', 'Converted base-settings to workspace-wide');
  });

  it('uninstalls declarations and exposes sync failures', async () => {
    const value = workspace({
      packages: [
        {
          name: 'agent-kit',
          repo: 'tools',
          into: null,
          worktrees: true,
          git_exclude: true,
        },
      ],
      pkg_sync: { status: 'error', error: 'repository unavailable', at: 1 },
    });
    const { host, notify } = mount(value);
    expect(host.textContent).toContain('sync failed');

    button(host, 'Uninstall').click();

    await vi.waitFor(() => expect(api.wsPackageRemove).toHaveBeenCalledWith('ws-1', 'agent-kit'));
    expect(notify).toHaveBeenCalledWith('success', 'Uninstalled agent-kit');
  });

  it('shows catalog errors and retries loading', async () => {
    api.pkgAvailable
      .mockRejectedValueOnce(new Error('catalog offline'))
      .mockResolvedValueOnce([{ repo: 'core', name: 'base-settings', external: false }]);
    const { host } = mount(workspace());
    await vi.waitFor(() => expect(host.textContent).toContain('catalog offline'));

    button(host, 'Retry').click();

    await vi.waitFor(() => expect(api.pkgAvailable).toHaveBeenCalledTimes(2));
    await vi.waitFor(() =>
      expect(host.querySelector('option[value="core/base-settings"]')).not.toBeNull(),
    );
  });
});
