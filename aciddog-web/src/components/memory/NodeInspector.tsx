import { createMemo, createSignal, For, Show } from 'solid-js';
import { ArrowLeft, ArrowRight, Link2, Plus, Save, Trash2, X } from 'lucide-solid';

import { Badge, Button, Input, Textarea } from '@forge/ui';
import {
  addMemoryLink,
  deleteMemoryLink,
  deleteMemoryNode,
  saveMemoryNode,
  type VaultTarget,
} from '../../api/client';
import type { MemoryLink, MemoryNode } from '../../api/types';
import { createValueEffect } from '../../state/props';
import type { Notify } from '../taskman/notify';

export interface NodeInspectorProps {
  target: VaultTarget;
  /** The selected node, or null while a brand-new node is being drafted. */
  node: MemoryNode | null;
  /** Every link in the vault — this panel picks out the selected node's. */
  links: MemoryLink[];
  /** Every node name in the vault, for the "add link" target picker. */
  nodeNames: string[];
  /** A write landed; the caller refetches and selects `name`. */
  onSaved: (name: string) => void;
  onDeleted: () => void;
  onClose: () => void;
  notify: Notify;
}

/**
 * The right-hand panel of the vault viewer: a node's name and content, its
 * incoming and outgoing links, and the destructive actions.
 *
 * Saves are explicit rather than per-keystroke on purpose — `memory.edit`
 * re-embeds the node on every write (`Store::edit_node` calls the embedder),
 * so a keystroke-driven save would re-run a model per character.
 */
export default function NodeInspector(props: NodeInspectorProps) {
  const [name, setName] = createSignal('');
  const [content, setContent] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [relation, setRelation] = createSignal('related-to');
  const [linkTarget, setLinkTarget] = createSignal('');
  const [addingLink, setAddingLink] = createSignal(false);

  const creating = () => props.node === null;
  // Reload the draft when the selection actually changes — a background
  // refetch that hands back the same node must not wipe half-typed edits.
  createValueEffect(
    () => props.node?.name ?? '',
    (selected) => {
      setName(selected);
      setContent(props.node?.content ?? '');
      setAddingLink(false);
      setLinkTarget('');
    },
  );

  const outgoing = createMemo(() => props.links.filter((link) => link.source === props.node?.name));
  const incoming = createMemo(() => props.links.filter((link) => link.target === props.node?.name));
  const linkCount = () => outgoing().length + incoming().length;
  // A node cannot link to itself, and the vault's other nodes are the only
  // valid targets — `link.add` resolves both ends by name.
  const linkTargets = createMemo(() =>
    props.nodeNames.filter((candidate) => candidate !== props.node?.name),
  );

  const fail = (action: string, error: unknown) =>
    props.notify('danger', `${action}: ${error instanceof Error ? error.message : String(error)}`);

  const save = async () => {
    const next = name().trim();
    if (!next) {
      props.notify('danger', 'A node needs a name');
      return;
    }
    setBusy(true);
    try {
      // An existing node is identified by the name it currently has; the typed
      // name only rides along as `new_name`, and only when it actually changed.
      const renamed = !creating() && next !== props.node!.name;
      const saved = await saveMemoryNode(
        props.target,
        creating() ? next : props.node!.name,
        content(),
        renamed ? next : undefined,
      );
      props.notify('success', saved.created ? `Created "${next}"` : `Saved "${next}"`);
      props.onSaved(saved.node.name);
    } catch (error) {
      fail('Save node', error);
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    const node = props.node;
    if (!node) return;
    const links = linkCount();
    const detail = links === 1 ? 'its 1 link' : `its ${links} links`;
    if (!window.confirm(`Delete node "${node.name}" and ${detail}? This cannot be undone.`)) return;
    setBusy(true);
    try {
      await deleteMemoryNode(props.target, node.name);
      props.notify('success', `Deleted "${node.name}"`);
      props.onDeleted();
    } catch (error) {
      fail('Delete node', error);
    } finally {
      setBusy(false);
    }
  };

  const unlink = async (link: MemoryLink) => {
    setBusy(true);
    try {
      await deleteMemoryLink(props.target, link);
      props.onSaved(props.node!.name);
    } catch (error) {
      fail('Remove link', error);
    } finally {
      setBusy(false);
    }
  };

  const link = async () => {
    const node = props.node;
    if (!node || !linkTarget()) return;
    setBusy(true);
    try {
      await addMemoryLink(props.target, {
        source: node.name,
        relation: relation().trim(),
        target: linkTarget(),
      });
      setAddingLink(false);
      setLinkTarget('');
      props.onSaved(node.name);
    } catch (error) {
      fail('Add link', error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <aside class="vault-inspector">
      <div class="vault-inspector-head">
        <h3>{creating() ? 'New node' : 'Node'}</h3>
        <button
          class="ftopbar-icon-btn"
          title="Close"
          aria-label="Close inspector"
          onClick={() => props.onClose()}
        >
          <X size={16} strokeWidth={1.5} />
        </button>
      </div>

      <Input
        label="Name"
        placeholder="what this memory is about"
        value={name()}
        disabled={busy()}
        onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
          setName(e.currentTarget.value)
        }
      />
      <Textarea
        label="Content"
        rows={10}
        placeholder="what the agent should remember"
        value={content()}
        disabled={busy()}
        onInput={(e: InputEvent & { currentTarget: HTMLTextAreaElement }) =>
          setContent(e.currentTarget.value)
        }
      />
      <div class="vault-inspector-actions">
        <Button
          size="sm"
          variant="secondary"
          disabled={busy() || !name().trim()}
          onClick={() => void save()}
        >
          <Save size={13} /> Save
        </Button>
        <Show when={!creating()}>
          <Button size="sm" variant="ghost" disabled={busy()} onClick={() => void remove()}>
            <Trash2 size={13} /> Delete
          </Button>
        </Show>
      </div>
      <Show when={props.node}>
        {(node) => (
          <p class="vault-inspector-meta">
            updated {node().updated_at.slice(0, 19).replace('T', ' ')}
          </p>
        )}
      </Show>

      {/* Links live on a saved node: `link.add` resolves both ends by name. */}
      <Show
        when={!creating()}
        fallback={<p class="vault-inspector-hint">Save this node before linking it to others.</p>}
      >
        <div class="vault-inspector-links">
          <div class="vault-inspector-links-head">
            <h4>
              <Link2 size={14} strokeWidth={1.5} /> Links
            </h4>
            <Show when={linkTargets().length > 0}>
              <Button
                size="sm"
                variant="ghost"
                disabled={busy()}
                onClick={() => setAddingLink((v) => !v)}
              >
                <Plus size={13} /> Add
              </Button>
            </Show>
          </div>

          <Show when={addingLink()}>
            <form
              class="vault-link-form"
              onSubmit={(event) => {
                event.preventDefault();
                void link();
              }}
            >
              <Input
                label="Relation"
                placeholder="related-to"
                value={relation()}
                onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setRelation(e.currentTarget.value)
                }
              />
              <label class="ffield">
                <span class="ffield-label">Target</span>
                <select
                  class="vault-link-select"
                  value={linkTarget()}
                  onInput={(event) => setLinkTarget(event.currentTarget.value)}
                >
                  <option value="">Pick a node…</option>
                  <For each={linkTargets()}>
                    {(candidate) => <option value={candidate}>{candidate}</option>}
                  </For>
                </select>
              </label>
              <Button
                type="submit"
                size="sm"
                variant="secondary"
                disabled={busy() || !linkTarget() || !relation().trim()}
              >
                <Plus size={13} /> Link
              </Button>
            </form>
          </Show>

          <Show when={linkCount() > 0} fallback={<p class="vault-inspector-hint">No links yet.</p>}>
            <For each={outgoing()}>
              {(edge) => (
                <div class="vault-link-row">
                  <ArrowRight size={13} strokeWidth={1.5} />
                  <Badge tone="neutral">{edge.relation}</Badge>
                  <span class="vault-link-peer">{edge.target}</span>
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={busy()}
                    onClick={() => void unlink(edge)}
                  >
                    <Trash2 size={13} />
                  </Button>
                </div>
              )}
            </For>
            <For each={incoming()}>
              {(edge) => (
                <div class="vault-link-row">
                  <ArrowLeft size={13} strokeWidth={1.5} />
                  <Badge tone="neutral">{edge.relation}</Badge>
                  <span class="vault-link-peer">{edge.source}</span>
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={busy()}
                    onClick={() => void unlink(edge)}
                  >
                    <Trash2 size={13} />
                  </Button>
                </div>
              )}
            </For>
          </Show>
        </div>
      </Show>
    </aside>
  );
}
