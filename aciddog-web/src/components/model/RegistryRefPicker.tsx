import { createEffect, createSignal, For, Show } from 'solid-js';

import { modelCall } from '../../api/client';
import type { Notify } from '../taskman/notify';

export interface PickedRef {
  host: string;
  repository: string;
  tag: string;
}

interface PickerRegistry {
  name: string;
  host: string;
}

/// Registry → repository → tag cascade over the registered OCI registries,
/// scoped to a namespace prefix (models/ or runners/). Emits the picked
/// reference parts (null while incomplete).
export default function RegistryRefPicker(props: {
  registries: PickerRegistry[];
  prefix: 'models/' | 'runners/';
  notify: Notify;
  onChange: (picked: PickedRef | null) => void;
}) {
  const [registryName, setRegistryName] = createSignal(props.registries[0]?.name ?? '');
  const [repos, setRepos] = createSignal<string[] | null>(null);
  const [repository, setRepository] = createSignal('');
  const [tags, setTags] = createSignal<string[] | null>(null);
  const [tag, setTag] = createSignal('');
  // Load failures shown inline (a toast is easy to miss and leaves the
  // select stuck on a misleading "no tags").
  const [loadError, setLoadError] = createSignal<string | null>(null);

  const host = () => props.registries.find((r) => r.name === registryName())?.host ?? '';

  const emit = (repo: string, picked: string) => {
    props.onChange(repo && picked ? { host: host(), repository: repo, tag: picked } : null);
  };

  const loadRepos = async (registry: string) => {
    setRepos(null);
    setRepository('');
    setTags(null);
    setTag('');
    emit('', '');
    if (!registry) return;
    setLoadError(null);
    try {
      const v = await modelCall<{ repositories: string[] }>('registry.catalog', {
        registry,
        prefix: props.prefix,
      });
      setRepos(v.repositories ?? []);
    } catch (error) {
      setRepos([]);
      setLoadError(`repositories: ${error instanceof Error ? error.message : String(error)}`);
    }
  };

  const loadTags = async (repo: string) => {
    setRepository(repo);
    setTags(null);
    setTag('');
    emit('', '');
    if (!repo) return;
    setLoadError(null);
    try {
      const v = await modelCall<{ tags: string[] }>('registry.tags', {
        registry: registryName(),
        repository: repo,
      });
      const list = v.tags ?? [];
      setTags(list);
      // A single tag (the common case for imports) selects itself.
      if (list.length === 1) {
        setTag(list[0]);
        emit(repo, list[0]);
      }
    } catch (error) {
      setTags([]);
      setLoadError(`tags: ${error instanceof Error ? error.message : String(error)}`);
    }
  };

  // Load the first registry's repositories on mount / registry list arrival.
  createEffect(() => {
    if (!registryName() && props.registries.length) setRegistryName(props.registries[0].name);
  });
  createEffect(() => {
    const registry = registryName();
    if (registry) void loadRepos(registry);
  });

  return (
    <div class="model-ref-picker">
      <div class="pkg-form-grid">
        <label class="pkg-promote-field">
          Registry
          <select value={registryName()} onInput={(e) => setRegistryName(e.currentTarget.value)}>
            <For each={props.registries}>
              {(r) => (
                <option value={r.name}>
                  {r.name} ({r.host})
                </option>
              )}
            </For>
          </select>
        </label>
        <label class="pkg-promote-field">
          Repository
          <select
            value={repository()}
            disabled={!repos()?.length}
            onInput={(e) => void loadTags(e.currentTarget.value)}
          >
            <option value="">
              {repos() === null
                ? 'loading…'
                : repos()!.length
                  ? 'pick a repository'
                  : `nothing under ${props.prefix}`}
            </option>
            <For each={repos() ?? []}>{(r) => <option value={r}>{r}</option>}</For>
          </select>
        </label>
        <label class="pkg-promote-field">
          Tag
          <select
            value={tag()}
            disabled={!tags()?.length}
            onInput={(e) => {
              setTag(e.currentTarget.value);
              emit(repository(), e.currentTarget.value);
            }}
          >
            <option value="">
              {!repository()
                ? 'pick a repository first'
                : tags() === null
                  ? 'loading…'
                  : tags()!.length
                    ? 'pick a tag'
                    : 'no tags'}
            </option>
            <For each={tags() ?? []}>{(t) => <option value={t}>{t}</option>}</For>
          </select>
        </label>
      </div>
      <Show when={repository() && tag()}>
        <p class="ws-settings-hint col-mono">
          {host()}/{repository()}:{tag()}
        </p>
      </Show>
      <Show when={loadError()}>
        <p class="ws-settings-hint model-error">
          {loadError()}{' '}
          <button
            type="button"
            class="model-picker-retry"
            onClick={() => {
              if (repository()) void loadTags(repository());
              else void loadRepos(registryName());
            }}
          >
            Retry
          </button>
        </p>
      </Show>
      <Show when={!loadError() && repos()?.length === 0}>
        <p class="ws-settings-hint">
          {props.prefix === 'models/'
            ? 'No models in this registry yet — import one from Hugging Face on the Models & runners page.'
            : 'No runner images in this registry yet — push one under runners/ first.'}
        </p>
      </Show>
    </div>
  );
}
