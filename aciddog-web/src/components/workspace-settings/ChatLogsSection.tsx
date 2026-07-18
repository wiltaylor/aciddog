import WorkspaceChatLogs from '../WorkspaceChatLogs';

// The archived agent-session browser, embedded as a settings section (it was
// previously a top-level sidebar view). Board cards still deep-link to the
// full-page view for a specific log.
export default function ChatLogsSection(props: { workspaceId: string }) {
  return (
    <div class="ws-settings-section">
      <h2>Chat logs</h2>
      <p class="ws-settings-hint">
        Archived agent session transcripts for this workspace, including their attached assets.
      </p>
      <div class="ws-chatlogs-embed">
        <WorkspaceChatLogs workspaceId={props.workspaceId} />
      </div>
    </div>
  );
}
