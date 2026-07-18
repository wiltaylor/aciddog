import { createMemo, Show } from 'solid-js';
import {
  Blocks,
  Bot,
  Brain,
  Clock,
  Columns3,
  FlaskConical,
  Gauge,
  GitBranch,
  ScrollText,
  SlidersHorizontal,
  SquareKanban,
  SquareTerminal,
  Tags,
} from 'lucide-solid';

import type { SessionStore } from '../state/session';
import WorkspacePackagesSection from './WorkspacePackagesSection';
import AgentDefsSection from './workspace-settings/AgentDefsSection';
import BenchmarkDefsSection from './workspace-settings/BenchmarkDefsSection';
import BoardsSection from './workspace-settings/BoardsSection';
import ChatLogsSection from './workspace-settings/ChatLogsSection';
import ColumnsSection from './workspace-settings/ColumnsSection';
import CronDefsSection from './workspace-settings/CronDefsSection';
import GeneralSection from './workspace-settings/GeneralSection';
import ReposSection from './workspace-settings/ReposSection';
import ScriptDefsSection from './workspace-settings/ScriptDefsSection';
import TagsSection from './workspace-settings/TagsSection';
import TestDefsSection from './workspace-settings/TestDefsSection';
import WorkspaceVaultsSection from './workspace-settings/WorkspaceVaultsSection';
import { ToastHost, createToast } from './taskman/notify';

// The workspace settings sub-pages, one section shown at a time (the global
// Settings pattern). App.tsx owns the selection so other views can deep-link
// to a specific section.
export type WorkspaceSettingsPage =
  | 'general'
  | 'boards'
  | 'columns'
  | 'tags'
  | 'repos'
  | 'packages'
  | 'vaults'
  | 'agents'
  | 'scripts'
  | 'tests'
  | 'benchmarks'
  | 'crons'
  | 'chatlogs';

// Per-workspace settings (sidebar cog): grouped section nav on the left,
// one section on the right. Each section lives in ./workspace-settings/.
export default function WorkspaceSettings(props: {
  session: SessionStore;
  page: WorkspaceSettingsPage;
  onPage: (page: WorkspaceSettingsPage) => void;
}) {
  const state = props.session.state;
  const { notify, toast } = createToast();
  const workspace = createMemo(() =>
    state.workspaces.find((w) => w.id === state.activeWorkspaceId),
  );
  const nav = (page: WorkspaceSettingsPage, label: string, IconCmp: typeof Blocks) => (
    <a classList={{ 'is-active': props.page === page }} onClick={() => props.onPage(page)}>
      <IconCmp size={14} strokeWidth={1.5} /> {label}
    </a>
  );

  return (
    <section class="workspace-index workspace-settings">
      <header class="workspace-index-head">
        <div>
          <span class="eyebrow">workspace.wcl</span>
          <h1>Settings</h1>
          <p>Boards, repositories, packages, agent definitions, automation and archives.</p>
        </div>
      </header>

      <Show when={workspace()}>
        {(w) => (
          <div class="settings-layout ws-settings-layout">
            <nav class="settings-nav">
              <div class="eyebrow">Workspace</div>
              {nav('general', 'General', SlidersHorizontal)}
              <div class="eyebrow">Board</div>
              {nav('boards', 'Boards', SquareKanban)}
              {nav('columns', 'Columns', Columns3)}
              {nav('tags', 'Tags', Tags)}
              <div class="eyebrow">Code</div>
              {nav('repos', 'Repositories', GitBranch)}
              {nav('packages', 'Packages', Blocks)}
              <div class="eyebrow">Agents</div>
              {nav('agents', 'Agent definitions', Bot)}
              {nav('scripts', 'Scripts', SquareTerminal)}
              <div class="eyebrow">Memory</div>
              {nav('vaults', 'Vaults', Brain)}
              <div class="eyebrow">Automation</div>
              {nav('tests', 'Tests', FlaskConical)}
              {nav('benchmarks', 'Benchmarks', Gauge)}
              {nav('crons', 'Cron jobs', Clock)}
              <div class="eyebrow">Archive</div>
              {nav('chatlogs', 'Chat logs', ScrollText)}
            </nav>

            <div class="settings-content">
              <Show when={props.page === 'general'}>
                <GeneralSection session={props.session} workspaceId={w().id} name={w().name} />
              </Show>
              <Show when={props.page === 'boards'}>
                <BoardsSection notify={notify} />
              </Show>
              <Show when={props.page === 'columns'}>
                <ColumnsSection notify={notify} />
              </Show>
              <Show when={props.page === 'tags'}>
                <TagsSection notify={notify} />
              </Show>
              <Show when={props.page === 'repos'}>
                <ReposSection
                  session={props.session}
                  workspaceId={w().id}
                  repos={w().repos}
                  notify={notify}
                />
              </Show>
              <Show when={props.page === 'packages'}>
                <WorkspacePackagesSection session={props.session} workspace={w()} notify={notify} />
              </Show>
              <Show when={props.page === 'vaults'}>
                <WorkspaceVaultsSection workspaceId={w().id} notify={notify} />
              </Show>
              <Show when={props.page === 'agents'}>
                <AgentDefsSection workspaceId={w().id} notify={notify} />
              </Show>
              <Show when={props.page === 'scripts'}>
                <ScriptDefsSection workspaceId={w().id} notify={notify} />
              </Show>
              <Show when={props.page === 'tests'}>
                <TestDefsSection
                  workspaceId={w().id}
                  repos={w().repos}
                  tests={w().tests}
                  notify={notify}
                />
              </Show>
              <Show when={props.page === 'benchmarks'}>
                <BenchmarkDefsSection
                  workspaceId={w().id}
                  repos={w().repos}
                  benchmarks={w().benchmarks}
                  notify={notify}
                />
              </Show>
              <Show when={props.page === 'crons'}>
                <CronDefsSection
                  workspaceId={w().id}
                  crons={w().crons}
                  cronRuns={w().cron_runs ?? []}
                  notify={notify}
                />
              </Show>
              <Show when={props.page === 'chatlogs'}>
                <ChatLogsSection workspaceId={w().id} />
              </Show>
            </div>
          </div>
        )}
      </Show>
      <ToastHost toast={toast} />
    </section>
  );
}
