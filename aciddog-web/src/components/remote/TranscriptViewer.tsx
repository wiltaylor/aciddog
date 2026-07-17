import { createMemo, For, onCleanup, onMount, Show } from 'solid-js';
import { Download, List, Terminal, X } from 'lucide-solid';
import { Button } from '@forge/ui';

export interface TranscriptListItem {
  id: string;
  bytes: number;
  modified?: string;
}

interface WireEvent {
  at?: string;
  kind?: string;
  data?: string;
}

export interface ParsedTranscriptEvent {
  at: string;
  kind: string;
  text: string;
}

function decodeBase64(value: string): string {
  try {
    const binary = atob(value);
    const bytes = Uint8Array.from(binary, (character) => character.charCodeAt(0));
    return new TextDecoder().decode(bytes);
  } catch {
    return '[invalid base64 payload]';
  }
}

/** Convert terminal control streams into readable plain text for the browser. */
export function cleanTerminalOutput(input: string): string {
  const output: string[] = [];
  for (let index = 0; index < input.length; index += 1) {
    const code = input.charCodeAt(index);
    if (code === 0x1b) {
      const introducer = input[index + 1];
      if (introducer === '[') {
        index += 2;
        while (index < input.length) {
          const current = input.charCodeAt(index);
          if (current >= 0x40 && current <= 0x7e) break;
          index += 1;
        }
      } else if (introducer === ']') {
        index += 2;
        while (index < input.length) {
          if (input.charCodeAt(index) === 0x07) break;
          if (input.charCodeAt(index) === 0x1b && input[index + 1] === '\\') {
            index += 1;
            break;
          }
          index += 1;
        }
      } else {
        index += 1;
      }
      continue;
    }
    if (code === 0x08) {
      output.pop();
      continue;
    }
    if (code === 0x0d || code === 0x07) continue;
    if (code < 0x20 && code !== 0x09 && code !== 0x0a) continue;
    output.push(input[index]);
  }
  return output.join('');
}

export function parseTranscript(content: string): ParsedTranscriptEvent[] {
  return content
    .split('\n')
    .filter((line) => line.trim())
    .map((line, index) => {
      try {
        const event = JSON.parse(line) as WireEvent;
        return {
          at: typeof event.at === 'string' ? event.at : '',
          kind: typeof event.kind === 'string' ? event.kind : 'unknown',
          text: typeof event.data === 'string' ? decodeBase64(event.data) : '',
        };
      } catch {
        return { at: '', kind: 'invalid', text: `Line ${index + 1}: ${line}` };
      }
    });
}

function formatEventText(event: ParsedTranscriptEvent): string {
  if (event.kind === 'output') return cleanTerminalOutput(event.text);
  if (event.kind === 'open') {
    try {
      return JSON.stringify(JSON.parse(event.text), null, 2);
    } catch {
      return event.text;
    }
  }
  return event.text;
}

function localTime(value: string): string {
  if (!value) return 'unknown time';
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

export default function TranscriptViewer(props: {
  item: TranscriptListItem;
  content: string;
  onClose: () => void;
  onDownload: () => void;
}) {
  const events = createMemo(() => parseTranscript(props.content));
  const output = createMemo(() =>
    cleanTerminalOutput(
      events()
        .filter((event) => event.kind === 'output')
        .map((event) => event.text)
        .join(''),
    ),
  );
  const session = createMemo(() => {
    const opened = events().find((event) => event.kind === 'open');
    if (!opened) return null;
    try {
      return JSON.parse(opened.text) as {
        machine?: string;
        agent?: string;
        elevated?: boolean;
        interactive?: boolean;
      };
    } catch {
      return null;
    }
  });
  const first = createMemo(() => events()[0]);
  const last = createMemo(() => events().at(-1));
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Escape') props.onClose();
  };
  onMount(() => window.addEventListener('keydown', onKeyDown));
  onCleanup(() => window.removeEventListener('keydown', onKeyDown));

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div
        class="taskman-modal remote-transcript-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="remote-transcript-title"
        onClick={(event) => event.stopPropagation()}
      >
        <header class="remote-transcript-head">
          <div class="remote-transcript-title">
            <span class="remote-transcript-kicker">SESSION RECORDER</span>
            <h2 id="remote-transcript-title">{session()?.machine || 'Remote shell'}</h2>
            <code>{props.item.id}</code>
          </div>
          <div class="remote-transcript-head-actions">
            <Button size="sm" variant="secondary" icon={Download} onClick={props.onDownload}>
              Download JSONL
            </Button>
            <button
              class="main-error-x"
              title="Close"
              aria-label="Close transcript"
              onClick={() => props.onClose()}
            >
              <X size={17} strokeWidth={1.5} />
            </button>
          </div>
        </header>

        <div class="remote-transcript-facts">
          <div>
            <span>Agent</span>
            <strong>{session()?.agent || 'unknown'}</strong>
          </div>
          <div>
            <span>Started</span>
            <strong>{localTime(first()?.at || '')}</strong>
          </div>
          <div>
            <span>Last event</span>
            <strong>{localTime(last()?.at || props.item.modified || '')}</strong>
          </div>
          <div>
            <span>Mode</span>
            <strong>
              {session()?.elevated ? 'Elevated' : 'Standard'} ·{' '}
              {session()?.interactive ? 'Interactive' : 'Structured'}
            </strong>
          </div>
        </div>

        <div class="remote-transcript-tabs">
          <input type="radio" name="transcript-view" id="transcript-terminal" checked />
          <label for="transcript-terminal">
            <Terminal size={14} /> Terminal
          </label>
          <input type="radio" name="transcript-view" id="transcript-events" />
          <label for="transcript-events">
            <List size={14} /> Events <span>{events().length}</span>
          </label>

          <section class="remote-transcript-terminal" aria-label="Terminal transcript">
            <pre>{output() || 'No terminal output was recorded.'}</pre>
          </section>
          <section class="remote-transcript-events" aria-label="Transcript event timeline">
            <For each={events()}>
              {(event) => (
                <article class={`remote-transcript-event is-${event.kind}`}>
                  <div class="remote-transcript-event-rail">
                    <span>{event.kind}</span>
                    <time>{localTime(event.at)}</time>
                  </div>
                  <Show when={formatEventText(event)}>
                    <pre>{formatEventText(event)}</pre>
                  </Show>
                </article>
              )}
            </For>
          </section>
        </div>
      </div>
    </div>
  );
}
