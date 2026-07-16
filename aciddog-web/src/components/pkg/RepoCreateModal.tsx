import { createEffect, createSignal, For, onMount, Show } from 'solid-js';
import { GitBranchPlus, Github, Link2 } from 'lucide-solid';

import { Button } from '@forge/ui';
import { gitCreds, pkgDraftGithubOwners, pkgDraftRepoConnect } from '../../api/client';
import type { GitCredential, PkgGithubOwner } from '../../api/types';
import { createResourceList } from '../../state/resourceList';

const KEBAB = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;

export default function RepoCreateModal(props: {
  onClose: () => void;
  onCreated: (repo: string) => void;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [mode, setMode] = createSignal<'github' | 'connect'>('github');
  const credentials = createResourceList<GitCredential>(gitCreds);
  const [credential, setCredential] = createSignal('');
  const [owners, setOwners] = createSignal<PkgGithubOwner[]>([]);
  const [owner, setOwner] = createSignal('');
  const [name, setName] = createSignal('');
  const [description, setDescription] = createSignal('');
  const [url, setUrl] = createSignal('');
  const [visibility, setVisibility] = createSignal<'private' | 'public'>('private');
  const [busy, setBusy] = createSignal(false);
  const [loadingOwners, setLoadingOwners] = createSignal(false);

  const githubCredentials = () => credentials.items().filter((c) => c.kind === 'github_token');
  const validName = () => KEBAB.test(name().trim()) && name().trim().length <= 64;
  const valid = () =>
    validName() &&
    (mode() === 'github'
      ? !!credential() && !!owner()
      : url().trim().startsWith('https://') || url().trim().startsWith('/'));

  function notifyError(e: unknown) {
    props.notify('danger', e instanceof Error ? e.message : String(e));
  }

  function ownersFailed(e: unknown) {
    setOwners([]);
    setOwner('');
    notifyError(e);
  }

  onMount(() => {
    void credentials.reload().then(() => {
      setCredential(credentials.items().find((c) => c.kind === 'github_token')?.name ?? '');
    });
  });

  createEffect(() => {
    const selected = credential();
    if (mode() !== 'github' || !selected) {
      setOwners([]);
      setOwner('');
      return;
    }
    setLoadingOwners(true);
    void pkgDraftGithubOwners(selected)
      .then((rows) => {
        setOwners(rows);
        setOwner((current) =>
          rows.some((row) => row.login === current) ? current : (rows[0]?.login ?? ''),
        );
      })
      .catch(ownersFailed)
      .finally(() => setLoadingOwners(false));
  });

  async function submit() {
    if (!valid() || busy()) return;
    setBusy(true);
    try {
      const repo = await pkgDraftRepoConnect({
        mode: mode(),
        name: name().trim(),
        description: description().trim(),
        credential: credential() || undefined,
        ...(mode() === 'github'
          ? { owner: owner(), private: visibility() === 'private' }
          : { url: url().trim() }),
      });
      props.notify(
        'success',
        repo.initialized ? `Created package repository ${repo.name}` : `Connected ${repo.name}`,
      );
      props.onCreated(repo.name);
      props.onClose();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div class="taskman-modal-backdrop" onClick={() => !busy() && props.onClose()}>
      <div class="taskman-modal pkg-repo-modal" onClick={(e) => e.stopPropagation()}>
        <div class="pkg-modal-kicker">PACKAGE SOURCE</div>
        <h2>New repository</h2>
        <p class="sub">Create the Git remote here, or connect one you already own.</p>

        <div class="pkg-mode-switch" role="tablist" aria-label="Repository setup mode">
          <button
            type="button"
            classList={{ 'is-active': mode() === 'github' }}
            onClick={() => setMode('github')}
          >
            <Github size={15} /> Create on GitHub
          </button>
          <button
            type="button"
            classList={{ 'is-active': mode() === 'connect' }}
            onClick={() => setMode('connect')}
          >
            <Link2 size={15} /> Connect remote
          </button>
        </div>

        <form
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          <div class="pkg-form-grid">
            <label class="pkg-promote-field">
              Repository name
              <input
                autofocus
                placeholder="agent-toolkit"
                value={name()}
                onInput={(e) => setName(e.currentTarget.value)}
              />
            </label>
            <Show when={mode() === 'github'}>
              <label class="pkg-promote-field">
                Visibility
                <select
                  value={visibility()}
                  onInput={(e) => setVisibility(e.currentTarget.value as 'private' | 'public')}
                >
                  <option value="private">Private</option>
                  <option value="public">Public</option>
                </select>
              </label>
            </Show>
          </div>
          <Show when={name().trim() && !validName()}>
            <p class="pkg-promote-conflict">
              Use kebab-case: lowercase letters, numbers and dashes.
            </p>
          </Show>

          <label class="pkg-promote-field">
            Description <span class="pkg-field-optional">optional</span>
            <input
              placeholder="Reusable agents and skills for my team"
              value={description()}
              maxlength={500}
              onInput={(e) => setDescription(e.currentTarget.value)}
            />
          </label>

          <Show
            when={mode() === 'github'}
            fallback={
              <>
                <label class="pkg-promote-field">
                  Git URL
                  <input
                    placeholder="https://github.com/you/agent-toolkit.git"
                    value={url()}
                    onInput={(e) => setUrl(e.currentTarget.value)}
                  />
                </label>
                <label class="pkg-promote-field">
                  Credential <span class="pkg-field-optional">optional for public repos</span>
                  <select
                    value={credential()}
                    onInput={(e) => setCredential(e.currentTarget.value)}
                  >
                    <option value="">No credential</option>
                    <For each={credentials.items()}>
                      {(c) => <option value={c.name}>{c.label || c.name}</option>}
                    </For>
                  </select>
                </label>
              </>
            }
          >
            <div class="pkg-form-grid">
              <label class="pkg-promote-field">
                GitHub credential
                <select value={credential()} onInput={(e) => setCredential(e.currentTarget.value)}>
                  <Show when={githubCredentials().length === 0}>
                    <option value="">No GitHub token saved</option>
                  </Show>
                  <For each={githubCredentials()}>
                    {(c) => <option value={c.name}>{c.label || c.name}</option>}
                  </For>
                </select>
              </label>
              <label class="pkg-promote-field">
                Owner
                <select
                  value={owner()}
                  disabled={loadingOwners() || owners().length === 0}
                  onInput={(e) => setOwner(e.currentTarget.value)}
                >
                  <Show when={loadingOwners()}>
                    <option>Loading…</option>
                  </Show>
                  <For each={owners()}>
                    {(row) => (
                      <option value={row.login}>
                        {row.login} · {row.kind}
                      </option>
                    )}
                  </For>
                </select>
              </label>
            </div>
            <Show when={githubCredentials().length === 0}>
              <p class="pkg-inline-note">
                Save a GitHub token under Git credentials before creating a repository.
              </p>
            </Show>
          </Show>

          <Show when={credentials.error()}>
            <p class="pkg-promote-conflict">
              Failed to load git credentials: {credentials.error()}
            </p>
          </Show>

          <div class="taskman-modal-actions">
            <Button variant="ghost" type="button" disabled={busy()} onClick={() => props.onClose()}>
              Cancel
            </Button>
            <Button icon={GitBranchPlus} type="submit" disabled={!valid() || busy()}>
              {busy()
                ? 'Preparing repository…'
                : mode() === 'github'
                  ? 'Create repository'
                  : 'Connect repository'}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}
