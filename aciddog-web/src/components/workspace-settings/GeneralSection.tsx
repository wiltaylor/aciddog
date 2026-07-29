import { createSignal } from 'solid-js';

import { Button, Input } from '@forge/ui';
import { createValueEffect } from '../../state/props';
import type { SessionStore } from '../../state/session';

export default function GeneralSection(props: {
  session: SessionStore;
  workspaceId: string;
  name: string;
}) {
  const [name, setName] = createSignal(props.name);
  // Adopt the server's name only when it actually changes (another client
  // renamed it, or the workspace switched) — a background /api/state refresh
  // must not overwrite what the user is typing.
  createValueEffect(
    () => props.name,
    (value) => setName(value),
  );
  const dirty = () => name().trim() !== props.name && name().trim().length > 0;
  return (
    <div class="ws-settings-section">
      <h2>General</h2>
      <div class="ws-settings-row">
        <Input
          label="Workspace name"
          value={name()}
          onInput={(e: InputEvent) => setName((e.currentTarget as HTMLInputElement).value)}
        />
        <Button
          size="sm"
          variant="secondary"
          disabled={!dirty()}
          onClick={() => void props.session.renameWorkspace(props.workspaceId, name().trim())}
        >
          Rename
        </Button>
      </div>
    </div>
  );
}
