import { For, Show } from 'solid-js';
import { Box, ChevronRight, Download, Plus, Save, Trash2 } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import type {
  AvailablePackage,
  InstalledPackage,
  PkgDraftItem,
  PkgDraftPackage,
} from '../../../api/types';
import { GROUPS, itemSelection, type ItemSelection } from './types';

// The package landing view (no item selected): title, install/delete,
// manifest details form and the grouped item lists.
export default function PackageOverview(props: {
  pkg: () => PkgDraftPackage;
  repoName: () => string;
  isInstalled: () => InstalledPackage | undefined;
  busy: () => string | null;
  saving: () => boolean;
  metaDescription: () => string;
  metaLicense: () => string;
  metaDirty: () => boolean;
  onDescriptionInput: (value: string) => void;
  onLicenseInput: (value: string) => void;
  onSaveMetadata: () => void;
  onInstall: (p: AvailablePackage) => void;
  onDeletePackage: () => void;
  onAddItem: () => void;
  onPickItem: (item: ItemSelection) => void;
}) {
  return (
    <div class="pkg-overview">
      <section class="pkg-overview-title">
        <div class="pkg-title-mark">
          <Box size={25} />
        </div>
        <div>
          <span class="pkg-workshop-kicker">PACKAGE</span>
          <h2>{props.pkg().name}</h2>
          <div class="pkg-title-meta">
            <Badge tone="neutral">v{props.pkg().version ?? '—'}</Badge>
            <Show when={props.isInstalled()}>
              <Badge tone="success">installed</Badge>
            </Show>
          </div>
        </div>
        <div class="pkg-overview-title-actions">
          <Button
            size="sm"
            variant="ghost"
            icon={Download}
            disabled={props.busy() !== null}
            onClick={() =>
              props.onInstall({
                repo: props.repoName(),
                name: props.pkg().name,
                external: false,
              })
            }
          >
            Install package
          </Button>
          <Button size="sm" variant="ghost" icon={Trash2} onClick={() => props.onDeletePackage()}>
            Delete
          </Button>
        </div>
      </section>

      <section class="pkg-details-form">
        <div class="pkg-section-heading">
          <div>
            <span>Package details</span>
            <small>Stored in the package manifest for you.</small>
          </div>
          <Button
            size="sm"
            icon={Save}
            disabled={!props.metaDirty() || props.saving() || !props.metaDescription().trim()}
            onClick={() => props.onSaveMetadata()}
          >
            Save details
          </Button>
        </div>
        <div class="pkg-form-grid pkg-meta-grid">
          <label class="pkg-promote-field">
            Description
            <input
              value={props.metaDescription()}
              maxlength={500}
              onInput={(e) => props.onDescriptionInput(e.currentTarget.value)}
            />
          </label>
          <label class="pkg-promote-field">
            License
            <input
              placeholder="MIT"
              value={props.metaLicense()}
              onInput={(e) => props.onLicenseInput(e.currentTarget.value)}
            />
          </label>
        </div>
      </section>

      <section class="pkg-items-section">
        <div class="pkg-section-heading">
          <div>
            <span>Package contents</span>
            <small>These files are installed into each harness's native locations.</small>
          </div>
          <Button size="sm" icon={Plus} onClick={() => props.onAddItem()}>
            Add item
          </Button>
        </div>
        <div class="pkg-item-groups">
          <For each={GROUPS}>
            {(group) => {
              const items = () => (props.pkg()[group.key] as PkgDraftItem[] | undefined) ?? [];
              const Icon = group.icon;
              return (
                <div class="pkg-item-group">
                  <div class="pkg-item-group-head">
                    <Icon size={15} />
                    <span>{group.label}</span>
                    <b>{items().length}</b>
                  </div>
                  <Show
                    when={items().length > 0}
                    fallback={<div class="pkg-item-empty">None yet</div>}
                  >
                    <For each={items()}>
                      {(item) => {
                        const target = itemSelection(group.kind, item);
                        return (
                          <button onClick={() => props.onPickItem(target)}>
                            <span>{target.label}</span>
                            <ChevronRight size={14} />
                          </button>
                        );
                      }}
                    </For>
                  </Show>
                </div>
              );
            }}
          </For>
        </div>
      </section>
    </div>
  );
}
