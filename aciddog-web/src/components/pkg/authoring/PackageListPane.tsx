import { For, Show } from 'solid-js';
import { Box, PackagePlus } from 'lucide-solid';

import type { PkgDraftPackage, PkgDraftTree } from '../../../api/types';

// Middle workshop column: the selected repository's packages.
export default function PackageListPane(props: {
  loading: () => boolean;
  tree: () => PkgDraftTree | null;
  repoName: () => string;
  packageName: () => string;
  onNewPackage: () => void;
  onSelectPackage: (pkg: PkgDraftPackage) => void;
}) {
  return (
    <aside class="pkg-workshop-pane pkg-package-pane">
      <div class="pkg-pane-head">
        <span>Packages</span>
        <Show when={props.repoName()}>
          <button class="pkg-icon-action" title="New package" onClick={() => props.onNewPackage()}>
            <PackagePlus size={15} />
          </button>
        </Show>
      </div>
      <Show
        when={!props.loading()}
        fallback={<div class="pkg-workshop-empty">Preparing checkout…</div>}
      >
        <Show
          when={props.tree()}
          fallback={<div class="pkg-workshop-empty">Select a repository.</div>}
        >
          <Show
            when={(props.tree()?.packages.length ?? 0) > 0}
            fallback={
              <button class="pkg-first-package" onClick={() => props.onNewPackage()}>
                <Box size={22} />
                <strong>Add the first package</strong>
                <span>A package is the versioned unit people install.</span>
              </button>
            }
          >
            <div class="pkg-package-list">
              <For each={props.tree()?.packages ?? []}>
                {(pkg) => (
                  <button
                    class="pkg-package-row"
                    classList={{ 'is-active': pkg.name === props.packageName() }}
                    onClick={() => props.onSelectPackage(pkg)}
                  >
                    <span class="pkg-cube">
                      <Box size={16} />
                    </span>
                    <span class="pkg-package-copy">
                      <strong>{pkg.name}</strong>
                      <span>{pkg.description || 'No description yet'}</span>
                    </span>
                    <span class="pkg-version">v{pkg.version ?? '—'}</span>
                  </button>
                )}
              </For>
            </div>
          </Show>
        </Show>
      </Show>
    </aside>
  );
}
