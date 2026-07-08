import { createSignal, Show } from 'solid-js';

// A label that becomes an editable input on double-click. Enter commits (calls
// onRename), Esc/blur cancels. Single clicks still bubble so the surrounding
// row/tab can handle selection.
export default function InlineEdit(props: {
  value: string;
  onRename: (label: string) => void;
  class?: string;
}) {
  const [editing, setEditing] = createSignal(false);
  const [draft, setDraft] = createSignal(props.value);

  let input: HTMLInputElement | undefined;

  const begin = (e: MouseEvent) => {
    e.stopPropagation();
    setDraft(props.value);
    setEditing(true);
    queueMicrotask(() => {
      input?.focus();
      input?.select();
    });
  };

  const commit = () => {
    const next = draft().trim();
    if (next && next !== props.value) props.onRename(next);
    setEditing(false);
  };

  return (
    <Show
      when={editing()}
      fallback={
        <span
          class={props.class}
          onDblClick={begin}
          title="double-click to rename"
        >
          {props.value}
        </span>
      }
    >
      <input
        ref={input}
        class="inline-edit-input"
        value={draft()}
        onInput={(e) => setDraft(e.currentTarget.value)}
        onClick={(e) => e.stopPropagation()}
        onBlur={() => setEditing(false)}
        onKeyDown={(e) => {
          e.stopPropagation();
          if (e.key === 'Enter') commit();
          else if (e.key === 'Escape') setEditing(false);
        }}
      />
    </Show>
  );
}
