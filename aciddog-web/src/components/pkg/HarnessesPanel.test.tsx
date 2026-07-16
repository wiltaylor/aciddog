import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
  pkgHarnesses: vi.fn(),
  pkgHarnessInstall: vi.fn(),
  pkgHarnessUpdate: vi.fn(),
  runnerHarnessDefaults: vi.fn(),
  saveRunnerHarnessDefault: vi.fn(),
}));

vi.mock('../../api/client', () => api);

import HarnessesPanel from './HarnessesPanel';

let dispose: (() => void) | undefined;

function button(host: HTMLElement, text: string) {
  return [...host.querySelectorAll<HTMLButtonElement>('button')].find(
    (element) => element.textContent?.trim() === text,
  )!;
}

beforeEach(() => {
  api.pkgHarnesses.mockResolvedValue([
    {
      harness: 'claude',
      detected: true,
      binary: '/bin/claude',
      system_managed: false,
      version: '1.0',
      tools: [],
      system_prompt_modes: ['append', 'replace'],
    },
    {
      harness: 'copilot',
      detected: true,
      binary: '/bin/copilot',
      system_managed: false,
      version: '1.0',
      tools: [],
      system_prompt_modes: [],
    },
  ]);
  api.runnerHarnessDefaults.mockResolvedValue([
    { harness: 'claude', prompt: 'Be careful.', mode: 'append' },
  ]);
  api.saveRunnerHarnessDefault.mockResolvedValue([
    { harness: 'claude', prompt: 'Be exact.', mode: 'replace' },
  ]);
  api.pkgHarnessInstall.mockResolvedValue({ output: '' });
  api.pkgHarnessUpdate.mockResolvedValue({ output: '' });
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
  vi.clearAllMocks();
});

describe('HarnessesPanel system prompt defaults', () => {
  it('loads, edits and saves a supported harness default', async () => {
    const host = document.createElement('div');
    document.body.append(host);
    const notify = vi.fn();
    dispose = render(() => <HarnessesPanel notify={notify} />, host);
    await vi.waitFor(() => expect(host.textContent).toContain('Be careful.'));

    button(host, 'Configure').click();
    const mode = host.querySelector<HTMLSelectElement>('.harness-prompt-editor select')!;
    mode.value = 'replace';
    mode.dispatchEvent(new InputEvent('input', { bubbles: true }));
    const prompt = host.querySelector<HTMLTextAreaElement>('.harness-prompt-editor textarea')!;
    prompt.value = 'Be exact.';
    prompt.dispatchEvent(new InputEvent('input', { bubbles: true }));
    button(host, 'Save default').click();

    await vi.waitFor(() =>
      expect(api.saveRunnerHarnessDefault).toHaveBeenCalledWith('claude', 'Be exact.', 'replace'),
    );
    expect(notify).toHaveBeenCalledWith('success', 'Saved claude system prompt default');
  });

  it('marks Copilot unsupported without offering an editor', async () => {
    const host = document.createElement('div');
    document.body.append(host);
    dispose = render(() => <HarnessesPanel notify={vi.fn()} />, host);
    await vi.waitFor(() => expect(host.textContent).toContain('Copilot has no native'));
    const copilotRow = [
      ...host.querySelectorAll<HTMLTableRowElement>('.harness-prompt-table tr'),
    ].find((row) => row.textContent?.includes('copilot'))!;
    expect(copilotRow.textContent).toContain('unsupported');
    expect(copilotRow.textContent).not.toContain('Configure');
  });
});
