import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

// The sidebar only reads these module singletons for its badges; stub them so
// the test doesn't drag the daemon stores (and their fetches) in.
vi.mock('../state/taskman', () => ({
  taskman: {
    state: { boards: [], chats: [] },
    activeBoardId: () => null,
    unreadForWorkspace: () => 0,
  },
}));
vi.mock('../state/tests', () => ({
  testsStore: { state: { runs: [] } },
}));

import type { Workspace } from '../api/types';
import type { SessionStore } from '../state/session';
import Sidebar, { type WorkspaceView } from './Sidebar';

let dispose: (() => void) | undefined;

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

function workspace(overrides: Partial<Workspace> = {}): Workspace {
  return {
    id: 'ws-1',
    number: 1,
    name: 'Main',
    root: '/work/main',
    repos: [{ name: 'app', url: 'https://example.com/app.git' }],
    packages: [],
    tests: [],
    crons: [],
    leaders: [],
    ...overrides,
  };
}

function mount(opts: {
  workspaces: Workspace[];
  activeWorkspaceId: string | null;
  activeView?: WorkspaceView;
  dashboardActive?: boolean;
}) {
  const host = document.createElement('div');
  document.body.append(host);
  const onView = vi.fn();
  const onDashboard = vi.fn();
  const session = {
    state: {
      workspaces: opts.workspaces,
      panes: [],
      activeWorkspaceId: opts.activeWorkspaceId,
    },
    selectWorkspace: vi.fn(),
  } as unknown as SessionStore;
  dispose = render(
    () => (
      <Sidebar
        session={session}
        activeView={opts.activeView ?? 'workspace'}
        onView={onView}
        dashboardActive={opts.dashboardActive}
        onDashboard={onDashboard}
      />
    ),
    host,
  );
  return { host, onView, onDashboard, session };
}

const subnavLabels = (host: HTMLElement) =>
  [...host.querySelectorAll('.workspace-subnav > button')].map((b) => b.textContent?.trim());

const subnavButton = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll<HTMLButtonElement>('.workspace-subnav > button')].find(
    (b) => b.textContent?.trim() === label,
  );

describe('Sidebar Dashboard entry', () => {
  it('sits above the Workspaces section head', () => {
    const { host } = mount({ workspaces: [workspace()], activeWorkspaceId: 'ws-1' });
    const entry = host.querySelector('.side-dashboard')!;
    expect(entry.textContent?.trim()).toBe('Dashboard');
    expect(entry.compareDocumentPosition(host.querySelector('.side-head')!)).toBe(
      Node.DOCUMENT_POSITION_FOLLOWING,
    );
  });

  it('switches to the dashboard scope without changing the active workspace', () => {
    const { host, onDashboard, onView, session } = mount({
      workspaces: [workspace()],
      activeWorkspaceId: 'ws-1',
    });
    host.querySelector<HTMLButtonElement>('.side-dashboard')!.click();
    expect(onDashboard).toHaveBeenCalledTimes(1);
    expect(onView).not.toHaveBeenCalled();
    expect(session.selectWorkspace).not.toHaveBeenCalled();
  });

  it('is active only while the dashboard scope is showing', () => {
    const inactive = mount({ workspaces: [workspace()], activeWorkspaceId: 'ws-1' });
    expect(inactive.host.querySelector('.side-dashboard')!.classList.contains('is-active')).toBe(
      false,
    );
    dispose?.();
    dispose = undefined;
    document.body.replaceChildren();

    const active = mount({
      workspaces: [workspace()],
      activeWorkspaceId: 'ws-1',
      dashboardActive: true,
    });
    expect(active.host.querySelector('.side-dashboard')!.classList.contains('is-active')).toBe(
      true,
    );
  });
});

describe('Sidebar workspace Files entry', () => {
  it('lists Files above the repo entries for the active workspace', () => {
    const { host } = mount({ workspaces: [workspace()], activeWorkspaceId: 'ws-1' });
    const labels = subnavLabels(host);
    expect(labels).toContain('Files');
    // Workspace root first, then the repos checked out inside it.
    expect(labels.indexOf('Files')).toBeLessThan(labels.indexOf('app'));
  });

  it('navigates to the files view when clicked', () => {
    const { host, onView } = mount({ workspaces: [workspace()], activeWorkspaceId: 'ws-1' });
    subnavButton(host, 'Files')!.click();
    expect(onView).toHaveBeenCalledWith('files', undefined);
  });

  it('titles the entry with the workspace root', () => {
    const { host } = mount({
      workspaces: [workspace({ root: '/work/other' })],
      activeWorkspaceId: 'ws-1',
    });
    expect(subnavButton(host, 'Files')!.title).toBe('/work/other');
  });

  it('marks the entry active while the files view is shown', () => {
    const { host } = mount({
      workspaces: [workspace()],
      activeWorkspaceId: 'ws-1',
      activeView: 'files',
    });
    expect(subnavButton(host, 'Files')!.classList.contains('is-active')).toBe(true);
  });

  it('shows no subnav at all for a workspace that is not active', () => {
    const { host } = mount({
      workspaces: [workspace({ id: 'ws-2', name: 'Other' })],
      activeWorkspaceId: 'ws-1',
    });
    expect(subnavLabels(host)).toEqual([]);
  });
});
