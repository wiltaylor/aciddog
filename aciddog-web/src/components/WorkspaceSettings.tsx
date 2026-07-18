import { createMemo, Show } from 'solid-js';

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

// Per-workspace settings (sidebar cog): rename, the board's columns, repos
// and agent definitions — one scrolling page of sections. Each section lives
// in ./workspace-settings/.
export default function WorkspaceSettings(props: { session: SessionStore }) {
  const state = props.session.state;
  const { notify, toast } = createToast();
  const workspace = createMemo(() =>
    state.workspaces.find((w) => w.id === state.activeWorkspaceId),
  );

  return (
    <section class="workspace-index workspace-settings">
      <header class="workspace-index-head">
        <div>
          <span class="eyebrow">workspace.wcl</span>
          <h1>Settings</h1>
          <p>Name, board automation, repositories, packages, agent definitions and tests.</p>
        </div>
      </header>

      <Show when={workspace()}>
        {(w) => (
          <>
            <GeneralSection session={props.session} workspaceId={w().id} name={w().name} />
            <BoardsSection notify={notify} />
            <ColumnsSection notify={notify} />
            <TagsSection notify={notify} />
            <ReposSection
              session={props.session}
              workspaceId={w().id}
              repos={w().repos}
              notify={notify}
            />
            <WorkspacePackagesSection session={props.session} workspace={w()} notify={notify} />
            <WorkspaceVaultsSection workspaceId={w().id} notify={notify} />
            <AgentDefsSection workspaceId={w().id} notify={notify} />
            <ScriptDefsSection workspaceId={w().id} notify={notify} />
            <TestDefsSection
              workspaceId={w().id}
              repos={w().repos}
              tests={w().tests}
              notify={notify}
            />
            <BenchmarkDefsSection
              workspaceId={w().id}
              repos={w().repos}
              benchmarks={w().benchmarks}
              notify={notify}
            />
            <CronDefsSection
              workspaceId={w().id}
              crons={w().crons}
              cronRuns={w().cron_runs ?? []}
              notify={notify}
            />
            <ChatLogsSection workspaceId={w().id} />
          </>
        )}
      </Show>
      <ToastHost toast={toast} />
    </section>
  );
}
