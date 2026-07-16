import { For, Show } from 'solid-js';
import { ChevronRight, GitBranch, Plus } from 'lucide-solid';

import type { PkgDraftRepo } from '../../../api/types';

// Left workshop column: the configured package repositories.
export default function RepoListPane(props: {
  repos: () => PkgDraftRepo[] | null;
  repoName: () => string;
  onNewRepo: () => void;
  onOpenRepo: (name: string) => void;
}) {
  return (
    <aside class="pkg-workshop-pane pkg-repo-pane">
      <div class="pkg-pane-head">
        <span>Repositories</span>
        <button class="pkg-icon-action" title="New repository" onClick={() => props.onNewRepo()}>
          <Plus size={15} />
        </button>
      </div>
      <Show
        when={props.repos()}
        fallback={<div class="pkg-workshop-empty">Loading repositories…</div>}
      >
        <Show
          when={(props.repos() ?? []).length > 0}
          fallback={
            <button class="pkg-first-repo" onClick={() => props.onNewRepo()}>
              <GitBranch size={22} />
              <strong>Create your first repository</strong>
              <span>Start on GitHub or connect an existing remote.</span>
            </button>
          }
        >
          <div class="pkg-repo-list">
            <For each={props.repos() ?? []}>
              {(repo) => (
                <button
                  class="pkg-repo-row"
                  classList={{ 'is-active': repo.name === props.repoName() }}
                  onClick={() => props.onOpenRepo(repo.name)}
                >
                  <span class="pkg-repo-mark">
                    <GitBranch size={15} />
                  </span>
                  <span class="pkg-repo-copy">
                    <strong>{repo.name}</strong>
                    <span>{repo.url.replace(/^https:\/\//, '')}</span>
                  </span>
                  <Show when={repo.draft.dirty || repo.draft.ahead > 0}>
                    <span class="pkg-row-dot" title="Unpublished changes" />
                  </Show>
                  <ChevronRight size={14} />
                </button>
              )}
            </For>
          </div>
        </Show>
      </Show>
    </aside>
  );
}
