// The inspector is the only place the vault viewer writes from, so its save,
// delete and link flows are what these cover — with src/api/client mocked, the
// way AgentDefsSection.test.tsx does it.
import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
  addMemoryLink: vi.fn(),
  deleteMemoryLink: vi.fn(),
  deleteMemoryNode: vi.fn(),
  saveMemoryNode: vi.fn(),
}));
vi.mock('../../api/client', () => api);

import NodeInspector from './NodeInspector';
import type { MemoryLink, MemoryNode } from '../../api/types';

let dispose: (() => void) | undefined;

const TARGET = { vault: 'global/notes' };

const node = (name: string, content = 'body'): MemoryNode => ({
  id: `id-${name}`,
  name,
  content,
  created_at: '2026-07-01T10:00:00+00:00',
  updated_at: '2026-07-02T11:30:00+00:00',
});

function mount(
  overrides: {
    node?: MemoryNode | null;
    links?: MemoryLink[];
    nodeNames?: string[];
  } = {},
) {
  const host = document.createElement('div');
  document.body.append(host);
  const onSaved = vi.fn();
  const onDeleted = vi.fn();
  const onClose = vi.fn();
  const notify = vi.fn();
  dispose = render(
    () => (
      <NodeInspector
        target={TARGET}
        node={overrides.node === undefined ? node('alpha') : overrides.node}
        links={overrides.links ?? []}
        nodeNames={overrides.nodeNames ?? ['alpha', 'beta']}
        onSaved={onSaved}
        onDeleted={onDeleted}
        onClose={onClose}
        notify={notify}
      />
    ),
    host,
  );
  return { host, onSaved, onDeleted, onClose, notify };
}

function button(host: HTMLElement, label: string) {
  return [...host.querySelectorAll<HTMLButtonElement>('button')].find((element) =>
    element.textContent?.includes(label),
  )!;
}

function field(host: HTMLElement, label: string) {
  const wrapper = [...host.querySelectorAll('.ffield')].find((element) =>
    element.querySelector('.ffield-label')?.textContent?.includes(label),
  )!;
  return wrapper.querySelector<HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement>(
    'input, textarea, select',
  )!;
}

function type(input: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement, value: string) {
  input.value = value;
  input.dispatchEvent(new InputEvent('input', { bubbles: true }));
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

beforeEach(() => {
  vi.clearAllMocks();
  api.saveMemoryNode.mockResolvedValue({ node: node('alpha'), created: false });
  api.deleteMemoryNode.mockResolvedValue({ removed: true });
  api.addMemoryLink.mockResolvedValue({ source: 'alpha', relation: 'related-to', target: 'beta' });
  api.deleteMemoryLink.mockResolvedValue({ removed: true });
  window.confirm = vi.fn(() => true);
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.innerHTML = '';
});

describe('editing a node', () => {
  it('shows the selected node and saves an edit under its original name', async () => {
    const { host, onSaved } = mount();
    expect((field(host, 'Name') as HTMLInputElement).value).toBe('alpha');
    expect((field(host, 'Content') as HTMLTextAreaElement).value).toBe('body');

    type(field(host, 'Content'), 'rewritten');
    button(host, 'Save').click();
    await flush();

    // The daemon identifies the node by its CURRENT name; a new one would be
    // a create, so the edit has to go out under the old one.
    expect(api.saveMemoryNode).toHaveBeenCalledWith(TARGET, 'alpha', 'rewritten', undefined);
    expect(onSaved).toHaveBeenCalledWith('alpha');
  });

  it('sends the new name as a rename, not as a fresh node', async () => {
    const { host } = mount();
    type(field(host, 'Name'), 'renamed');
    button(host, 'Save').click();
    await flush();
    expect(api.saveMemoryNode).toHaveBeenCalledWith(TARGET, 'alpha', 'body', 'renamed');
  });

  it('refuses to save a node with no name', async () => {
    const { host, notify } = mount();
    type(field(host, 'Name'), '   ');
    // The button disables itself, so drive the same path the user would hit by
    // re-enabling it — what matters is that no write goes out.
    const save = button(host, 'Save');
    save.disabled = false;
    save.click();
    await flush();
    expect(api.saveMemoryNode).not.toHaveBeenCalled();
    expect(notify).not.toHaveBeenCalledWith('success', expect.anything());
  });

  it('creates a node when there is nothing selected yet', async () => {
    api.saveMemoryNode.mockResolvedValue({ node: node('gamma'), created: true });
    const { host, onSaved } = mount({ node: null });
    type(field(host, 'Name'), 'gamma');
    type(field(host, 'Content'), 'brand new');
    button(host, 'Save').click();
    await flush();
    expect(api.saveMemoryNode).toHaveBeenCalledWith(TARGET, 'gamma', 'brand new', undefined);
    expect(onSaved).toHaveBeenCalledWith('gamma');
  });

  it('hides the link controls until the node exists', () => {
    const { host } = mount({ node: null });
    expect(host.textContent).toContain('Save this node before linking');
    expect(button(host, 'Delete')).toBeUndefined();
  });
});

describe('deleting a node', () => {
  const links: MemoryLink[] = [
    { source: 'alpha', relation: 'related-to', target: 'beta' },
    { source: 'beta', relation: 'cites', target: 'alpha' },
  ];

  it('names the node and its link count in the confirm, then deletes', async () => {
    const { host, onDeleted } = mount({ links });
    button(host, 'Delete').click();
    await flush();
    const prompt = (window.confirm as ReturnType<typeof vi.fn>).mock.calls[0][0] as string;
    expect(prompt).toContain('"alpha"');
    expect(prompt).toContain('its 2 links');
    expect(api.deleteMemoryNode).toHaveBeenCalledWith(TARGET, 'alpha');
    expect(onDeleted).toHaveBeenCalled();
  });

  it('does nothing when the confirm is declined', async () => {
    window.confirm = vi.fn(() => false);
    const { host, onDeleted } = mount({ links });
    button(host, 'Delete').click();
    await flush();
    expect(api.deleteMemoryNode).not.toHaveBeenCalled();
    expect(onDeleted).not.toHaveBeenCalled();
  });
});

describe('links', () => {
  const links: MemoryLink[] = [
    { source: 'alpha', relation: 'related-to', target: 'beta' },
    { source: 'gamma', relation: 'cites', target: 'alpha' },
  ];

  it('lists both directions with their relation and peer', () => {
    const { host } = mount({ links, nodeNames: ['alpha', 'beta', 'gamma'] });
    const rows = [...host.querySelectorAll('.vault-link-row')].map((row) => row.textContent);
    expect(rows).toHaveLength(2);
    expect(rows[0]).toContain('related-to');
    expect(rows[0]).toContain('beta');
    expect(rows[1]).toContain('cites');
    expect(rows[1]).toContain('gamma');
  });

  it('adds a link from the selected node and refreshes', async () => {
    const { host, onSaved } = mount({ nodeNames: ['alpha', 'beta'] });
    button(host, 'Add').click();
    type(field(host, 'Relation'), 'depends_on');
    type(field(host, 'Target'), 'beta');
    button(host, 'Link').click();
    await flush();
    expect(api.addMemoryLink).toHaveBeenCalledWith(TARGET, {
      source: 'alpha',
      relation: 'depends_on',
      target: 'beta',
    });
    expect(onSaved).toHaveBeenCalledWith('alpha');
  });

  it('never offers the node itself as a link target', () => {
    const { host } = mount({ nodeNames: ['alpha', 'beta', 'gamma'] });
    button(host, 'Add').click();
    const options = [...field(host, 'Target').querySelectorAll('option')].map((o) =>
      o.getAttribute('value'),
    );
    expect(options).not.toContain('alpha');
    expect(options).toContain('beta');
    expect(options).toContain('gamma');
  });

  it('removes a link and refreshes', async () => {
    const { host, onSaved } = mount({ links });
    const row = host.querySelector('.vault-link-row')!;
    row.querySelector('button')!.click();
    await flush();
    expect(api.deleteMemoryLink).toHaveBeenCalledWith(TARGET, links[0]);
    expect(onSaved).toHaveBeenCalledWith('alpha');
  });
});
