import { createEffect, createSignal, For, Match, onMount, Show, Switch } from 'solid-js';
import { FolderGit2, GitBranchPlus, Github, Link2 } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import {
  gitCreds,
  pkgDraftGithubOwners,
  pkgDraftGithubRepos,
  pkgDraftRepoConnect,
} from '../../api/client';
import type { GitCredential, PkgGithubOwner, PkgGithubRepo } from '../../api/types';
import { createResourceList } from '../../state/resourceList';

const KEBAB = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;

// GitHub repo names allow chars our catalog names don't — derive a valid
// default the user can still edit.
const toKebab = (s: string) =>
  s
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 64);

export default function RepoCreateModal(props: {
  onClose: () => void;
  onCreated: (repo: string) => void;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [mode, setMode] = createSignal<'github' | 'import' | 'connect'>('github');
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
  const [repos, setRepos] = createSignal<PkgGithubRepo[]>([]);
  const [loadingRepos, setLoadingRepos] = createSignal(false);
  const [repoFilter, setRepoFilter] = createSignal('');
  const [picked, setPicked] = createSignal<PkgGithubRepo | null>(null);

  const githubCredentials = () => credentials.items().filter((c) => c.kind === 'github_token');
  const filteredRepos = () => {
    const f = repoFilter().trim().toLowerCase();
    return f ? repos().filter((r) => r.full_name.toLowerCase().includes(f)) : repos();
  };
  const validName = () => KEBAB.test(name().trim()) && name().trim().length <= 64;
  const valid = () =>
    validName() &&
    (mode() === 'github'
      ? !!credential() && !!owner()
      : mode() === 'import'
        ? !!credential() && !!picked()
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

  createEffect(() => {
    const selected = credential();
    if (mode() !== 'import' || !selected) {
      setRepos([]);
      setPicked(null);
      return;
    }
    setLoadingRepos(true);
    setPicked(null);
    void pkgDraftGithubRepos(selected)
      .then(setRepos)
      .catch((e) => {
        setRepos([]);
        notifyError(e);
      })
      .finally(() => setLoadingRepos(false));
  });

  function pickRepo(repo: PkgGithubRepo) {
    setPicked(repo);
    setName(toKebab(repo.name));
    if (!description().trim() && repo.description) setDescription(repo.description);
  }

  async function submit() {
    if (!valid() || busy()) return;
    setBusy(true);
    try {
      // Import = connect to the picked repo's clone URL (same bridge path as
      // a hand-typed remote, with the browsing credential attached).
      const repo = await pkgDraftRepoConnect({
        mode: mode() === 'github' ? 'github' : 'connect',
        name: name().trim(),
        description: description().trim(),
        credential: credential() || undefined,
        ...(mode() === 'github'
          ? { owner: owner(), private: visibility() === 'private' }
          : { url: mode() === 'import' ? (picked()?.clone_url ?? '') : url().trim() }),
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
        <p class="sub">
          Create the Git remote here, import an existing one from GitHub, or connect any remote by
          URL.
        </p>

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
            classList={{ 'is-active': mode() === 'import' }}
            onClick={() => setMode('import')}
          >
            <FolderGit2 size={15} /> Import from GitHub
          </button>
          <button
            type="button"
            classList={{ 'is-active': mode() === 'connect' }}
            onClick={() => setMode('connect')}
          >
            <Link2 size={15} /> Connect URL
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

          <Switch>
            <Match when={mode() === 'connect'}>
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
                <select value={credential()} onInput={(e) => setCredential(e.currentTarget.value)}>
                  <option value="">No credential</option>
                  <For each={credentials.items()}>
                    {(c) => <option value={c.name}>{c.label || c.name}</option>}
                  </For>
                </select>
              </label>
            </Match>
            <Match when={mode() === 'import'}>
              <div class="pkg-form-grid">
                <label class="pkg-promote-field">
                  GitHub credential
                  <select
                    value={credential()}
                    onInput={(e) => setCredential(e.currentTarget.value)}
                  >
                    <Show when={githubCredentials().length === 0}>
                      <option value="">No GitHub token saved</option>
                    </Show>
                    <For each={githubCredentials()}>
                      {(c) => <option value={c.name}>{c.label || c.name}</option>}
                    </For>
                  </select>
                </label>
                <label class="pkg-promote-field">
                  Search
                  <input
                    placeholder="filter by name…"
                    value={repoFilter()}
                    onInput={(e) => setRepoFilter(e.currentTarget.value)}
                  />
                </label>
              </div>
              <div class="pkg-repo-pick" role="listbox" aria-label="GitHub repositories">
                <Show
                  when={!loadingRepos()}
                  fallback={<p class="sub pkg-repo-pick-empty">Loading repositories…</p>}
                >
                  <Show
                    when={filteredRepos().length > 0}
                    fallback={
                      <p class="sub pkg-repo-pick-empty">
                        {credential()
                          ? 'No repositories match.'
                          : 'Pick a GitHub credential to browse.'}
                      </p>
                    }
                  >
                    <For each={filteredRepos()}>
                      {(repo) => (
                        <button
                          type="button"
                          classList={{ 'is-active': picked()?.full_name === repo.full_name }}
                          onClick={() => pickRepo(repo)}
                        >
                          <span class="pkg-repo-pick-name">{repo.full_name}</span>
                          <Show when={repo.private}>
                            <Badge tone="warning">private</Badge>
                          </Show>
                          <Show when={repo.description}>
                            <span class="pkg-repo-pick-desc">{repo.description}</span>
                          </Show>
                        </button>
                      )}
                    </For>
                  </Show>
                </Show>
              </div>
              <p class="pkg-inline-note">
                Only Aciddog package repositories (containing <code>repo.wcl</code>) or empty
                repositories can be imported.
              </p>
              <Show when={githubCredentials().length === 0}>
                <p class="pkg-inline-note">
                  Save a GitHub token under Git credentials to browse your repositories.
                </p>
              </Show>
            </Match>
            <Match when={mode() === 'github'}>
              <div class="pkg-form-grid">
                <label class="pkg-promote-field">
                  GitHub credential
                  <select
                    value={credential()}
                    onInput={(e) => setCredential(e.currentTarget.value)}
                  >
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
            </Match>
          </Switch>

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
                  : mode() === 'import'
                    ? 'Import repository'
                    : 'Connect repository'}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}
