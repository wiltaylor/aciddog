import type { TaskTag } from '../../api/types';

export default function TagChip(props: { tag: TaskTag }) {
  return <span class={`task-tag task-tag-${props.tag.color}`}>{props.tag.name}</span>;
}
