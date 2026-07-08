import { Badge } from '../forge/ui';
import type { AgentStatus } from '../api/types';

// Map herdr's semantic agent states onto Forge badge/dot tones.
export function statusTone(status?: AgentStatus): string {
  switch (status) {
    case 'working':
      return 'info';
    case 'blocked':
      return 'danger';
    case 'done':
      return 'success';
    default:
      return 'neutral';
  }
}

export function StatusBadge(props: { status?: AgentStatus }) {
  return (
    <Badge tone={statusTone(props.status)} dot>
      {props.status ?? 'unknown'}
    </Badge>
  );
}
