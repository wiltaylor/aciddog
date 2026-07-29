import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
  fsList: vi.fn(),
  fsRead: vi.fn(),
  gitDiff: vi.fn(),
  gitStatus: vi.fn(),
}));

vi.mock('../api/client', () => api);

import FileBrowser from './FileBrowser';

let dispose: (() => void) | undefined;

const flush = () => new Promise((resolve) => setTimeout(resolve, 20));

beforeEach(() => {
  api.fsList.mockReset();
  api.fsRead.mockReset();
  api.gitDiff.mockReset();
  api.gitStatus.mockReset();
  api.fsList.mockResolvedValue({
    entries: [
      { name: 'repo', type: 'dir' },
      { name: 'workspace.wcl', type: 'file' },
    ],
  });
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

async function mount(props: { dir: string; class?: string }) {
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(() => <FileBrowser dir={props.dir} class={props.class} />, host);
  await flush();
  return host;
}

const rowNames = (host: HTMLElement) =>
  [...host.querySelectorAll('.tree-row .tree-name')].map((n) => n.textContent);
const modeButton = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll<HTMLButtonElement>('.files-modes button')].find(
    (b) => b.textContent?.trim() === label,
  )!;

describe('FileBrowser rooted at a workspace root', () => {
  it('appends the host class to the root container', async () => {
    const host = await mount({ dir: '/work/main', class: 'workspace-files-view' });
    const view = host.querySelector('.files-view')!;
    expect(view.classList.contains('workspace-files-view')).toBe(true);
  });

  it('keeps the bare class when the host passes none', async () => {
    const host = await mount({ dir: '/work/main' });
    expect(host.querySelector('.files-view')!.className).toBe('files-view');
  });

  it('expands the root and lists what is inside it, repo checkouts included', async () => {
    const host = await mount({ dir: '/work/main', class: 'workspace-files-view' });
    expect(api.fsList).toHaveBeenCalledWith('/work/main');
    expect(host.querySelector('.files-root')!.textContent).toBe('/work/main');
    // The root row itself, then its children — the nested repo checkout is a
    // plain directory here, browsable through the same tree.
    expect(rowNames(host)).toEqual(['main', 'repo', 'workspace.wcl']);
  });

  it('opens a workspace-root file that belongs to no repo', async () => {
    api.fsRead.mockResolvedValue({
      path: '/work/main/workspace.wcl',
      content: 'workspace {}\n',
      binary: false,
    });
    const host = await mount({ dir: '/work/main', class: 'workspace-files-view' });
    const file = [...host.querySelectorAll<HTMLElement>('.tree-row.is-file')].find((r) =>
      r.textContent?.includes('workspace.wcl'),
    )!;
    file.click();
    await flush();
    expect(api.fsRead).toHaveBeenCalledWith('/work/main/workspace.wcl');
    expect(host.querySelector('.code-view')).toBeTruthy();
  });

  it('reports a non-repo root as "Not a git repository." rather than an error', async () => {
    api.gitStatus.mockRejectedValue(new Error('not a git repository'));
    const host = await mount({ dir: '/work/main', class: 'workspace-files-view' });
    modeButton(host, 'Git diff').click();
    await flush();
    expect(host.querySelector('.files-side')!.textContent).toBe('Not a git repository.');
  });
});
