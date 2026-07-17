import { describe, expect, it } from 'vitest';

import { cleanTerminalOutput, parseTranscript } from './TranscriptViewer';

function event(kind: string, text: string) {
  return JSON.stringify({
    at: '2026-07-17T00:00:00Z',
    kind,
    data: btoa(text),
  });
}

describe('TranscriptViewer', () => {
  it('decodes JSONL event payloads', () => {
    const parsed = parseTranscript(`${event('command', 'uname -a')}\n${event('exit', '0')}\n`);

    expect(parsed).toEqual([
      { at: '2026-07-17T00:00:00Z', kind: 'command', text: 'uname -a' },
      { at: '2026-07-17T00:00:00Z', kind: 'exit', text: '0' },
    ]);
  });

  it('removes terminal title, color, paste-mode, bell, and carriage controls', () => {
    const raw = '\u001b]0;remote@host:~\u0007\u001b[?2004h\u001b[32mready\u001b[0m\r\n';

    expect(cleanTerminalOutput(raw)).toBe('ready\n');
  });

  it('keeps malformed transcript lines visible for auditing', () => {
    expect(parseTranscript('not-json')).toEqual([
      { at: '', kind: 'invalid', text: 'Line 1: not-json' },
    ]);
  });
});
