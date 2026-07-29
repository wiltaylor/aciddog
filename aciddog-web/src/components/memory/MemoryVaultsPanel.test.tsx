import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
  memoryVaults: vi.fn(),
  createMemoryVault: vi.fn(),
  deleteMemoryVault: vi.fn(),
}));

vi.mock('../../api/client', () => api);

import MemoryVaultsPanel from './MemoryVaultsPanel';

let dispose: (() => void) | undefined;

function button(host: HTMLElement, text: string) {
  return [...host.querySelectorAll<HTMLButtonElement>('button')].find(
    (element) => element.textContent?.trim() === text,
  )!;
}

function mount(props: Parameters<typeof MemoryVaultsPanel>[0]) {
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(() => <MemoryVaultsPanel {...props} />, host);
  return host;
}

beforeEach(() => {
  api.memoryVaults.mockResolvedValue([
    { id: 'v1', name: 'shared-knowledge', scope: 'global', path: '/vaults/shared-knowledge' },
    { id: 'v2', name: 'scoped', scope: 'workspace', workspace: 'ws', path: '/vaults/scoped' },
  ]);
  api.createMemoryVault.mockResolvedValue(undefined);
  api.deleteMemoryVault.mockResolvedValue(undefined);
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
  vi.clearAllMocks();
});

describe('MemoryVaultsPanel', () => {
  // t-7e2146d03d1a: the panel used to be written against .settings-panel /
  // .settings-list*, four class names no stylesheet ever defined, so Global
  // vaults was the one Settings page that rendered uncarded and unaligned.
  // It is now the house Settings pattern — a .settings-section card with the
  // rows in a .ftable, like Git credentials and Harnesses next door.
  it('renders as a settings-section card with the vaults in a table', async () => {
    const host = mount({ notify: vi.fn() });
    await vi.waitFor(() => expect(host.textContent).toContain('shared-knowledge'));

    expect(host.querySelector('.settings-section')).toBeTruthy();
    expect(host.querySelector('.settings-section > h2')?.textContent).toBe('Global memory vaults');
    expect(host.querySelector('.settings-section > p.sub')).toBeTruthy();

    const rows = host.querySelectorAll('table.ftable tbody tr');
    expect(rows.length).toBe(1);
    expect(rows[0]!.textContent).toContain('shared-knowledge');
    expect(rows[0]!.textContent).toContain('global');
    // Workspace-scoped vaults belong to the workspace settings page, not here.
    expect(host.textContent).not.toContain('scoped');
  });

  it('shows an empty state instead of a headerless table', async () => {
    api.memoryVaults.mockResolvedValue([]);
    const host = mount({ notify: vi.fn() });
    await vi.waitFor(() => expect(host.textContent).toContain('No global vaults yet.'));
    expect(host.querySelector('table.ftable')).toBeNull();
  });

  it('opens a vault in the graph viewer from its row', async () => {
    const onOpenVault = vi.fn();
    const host = mount({ notify: vi.fn(), onOpenVault });
    await vi.waitFor(() => expect(host.textContent).toContain('shared-knowledge'));

    button(host, 'Open').click();
    expect(onOpenVault).toHaveBeenCalledWith(
      expect.objectContaining({ name: 'shared-knowledge', scope: 'global' }),
    );
  });

  it('deletes a vault after confirmation and reloads', async () => {
    window.confirm = vi.fn(() => true);
    const notify = vi.fn();
    const host = mount({ notify });
    await vi.waitFor(() => expect(host.textContent).toContain('shared-knowledge'));

    button(host, 'Delete').click();
    await vi.waitFor(() =>
      expect(api.deleteMemoryVault).toHaveBeenCalledWith('shared-knowledge', 'global'),
    );
    await vi.waitFor(() => expect(notify).toHaveBeenCalledWith('success', 'Global vault deleted'));
    expect(api.memoryVaults).toHaveBeenCalledTimes(2);
  });
});
