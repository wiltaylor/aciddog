import { createMemo, createSignal, For, Show } from 'solid-js';
import { createStore } from 'solid-js/store';

import { Badge, Button } from '@forge/ui';
import { taskAnswerQuestions } from '../../api/client';
import type { TaskItem, TaskQuestion } from '../../api/types';
import { taskman, unansweredQuestions } from '../../state/taskman';
import type { Notify } from './notify';

interface Draft {
  selected: string[];
  text: string;
  followUp: string;
}

// Modal for answering the questions an agent attached to a card. Every kind
// allows an optional free-text note (the only input for freetext) plus an
// optional follow-up question back to the agent. One submit answers all open
// questions atomically; answering the last one unblocks the card and the
// daemon mails the assigned agent the full Q&A.
export default function QuestionsModal(props: {
  task: TaskItem;
  notify: Notify;
  onClose: () => void;
}) {
  const open = createMemo(() => unansweredQuestions(props.task));
  const answered = createMemo(() => (props.task.questions ?? []).filter((q) => q.answer));
  const [drafts, setDrafts] = createStore<Record<string, Draft>>(
    Object.fromEntries(open().map((q) => [q.id, { selected: [], text: '', followUp: '' }])),
  );
  const [submitting, setSubmitting] = createSignal(false);

  const draft = (id: string): Draft => drafts[id] ?? { selected: [], text: '', followUp: '' };

  const toggleSelect = (q: TaskQuestion, option: string) => {
    const current = draft(q.id).selected;
    const next =
      q.kind === 'multi_select'
        ? current.includes(option)
          ? current.filter((o) => o !== option)
          : [...current, option]
        : [option];
    setDrafts(q.id, 'selected', next);
  };

  const valid = (q: TaskQuestion) => {
    const d = draft(q.id);
    if (q.kind === 'freetext') return d.text.trim().length > 0;
    return d.selected.length > 0;
  };
  const allValid = createMemo(() => open().every(valid));

  const submit = async () => {
    if (!allValid() || submitting()) return;
    setSubmitting(true);
    try {
      const answers = open().map((q) => {
        const d = draft(q.id);
        return {
          question: q.id,
          ...(q.kind === 'freetext' ? {} : { selected: d.selected }),
          ...(d.text.trim() ? { text: d.text.trim() } : {}),
          ...(d.followUp.trim() ? { follow_up: d.followUp.trim() } : {}),
        };
      });
      const ok = await taskman.mutate(() => taskAnswerQuestions(props.task.id, answers));
      if (ok) {
        props.notify('success', 'Answers sent — the agent will pick them up');
        props.onClose();
      }
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div class="taskman-modal taskman-questions-modal" onClick={(e) => e.stopPropagation()}>
        <h2>{open().length > 0 ? 'Questions from the agent' : 'Answered questions'}</h2>
        <For each={open()}>
          {(q) => (
            <div class="taskman-question">
              <div class="taskman-question-prompt">{q.prompt}</div>
              <Show when={q.kind === 'single_select' || q.kind === 'multi_select'}>
                <div class="taskman-question-options">
                  <For each={q.options}>
                    {(option) => (
                      <label class="taskman-check">
                        <input
                          type={q.kind === 'multi_select' ? 'checkbox' : 'radio'}
                          name={q.id}
                          checked={draft(q.id).selected.includes(option)}
                          onInput={() => toggleSelect(q, option)}
                        />
                        <span>{option}</span>
                      </label>
                    )}
                  </For>
                </div>
              </Show>
              <Show when={q.kind === 'boolean'}>
                <div class="taskman-question-options">
                  <For each={['yes', 'no']}>
                    {(option) => (
                      <label class="taskman-check">
                        <input
                          type="radio"
                          name={q.id}
                          checked={draft(q.id).selected.includes(option)}
                          onInput={() => toggleSelect(q, option)}
                        />
                        <span>{option}</span>
                      </label>
                    )}
                  </For>
                </div>
              </Show>
              <label class="taskman-field">
                <span class="eyebrow">{q.kind === 'freetext' ? 'Answer' : 'Note (optional)'}</span>
                <textarea
                  class="task-textarea"
                  rows={2}
                  value={draft(q.id).text}
                  onInput={(e) => setDrafts(q.id, 'text', e.currentTarget.value)}
                />
              </label>
              <label class="taskman-field">
                <span class="eyebrow">Follow-up question (optional)</span>
                <input
                  class="finput"
                  value={draft(q.id).followUp}
                  placeholder="Ask the agent something back…"
                  onInput={(e) => setDrafts(q.id, 'followUp', e.currentTarget.value)}
                />
              </label>
            </div>
          )}
        </For>
        <Show when={answered().length > 0}>
          <div class="taskman-question-answered">
            <div class="eyebrow">Already answered</div>
            <For each={answered()}>
              {(q) => (
                <div class="taskman-question is-answered">
                  <div class="taskman-question-prompt">{q.prompt}</div>
                  <div class="taskman-question-answer">
                    <Show when={q.answer!.selected.length > 0}>
                      <For each={q.answer!.selected}>{(s) => <Badge tone="info">{s}</Badge>}</For>
                    </Show>
                    <Show when={q.answer!.text}>
                      <span>{q.answer!.text}</span>
                    </Show>
                  </div>
                  <Show when={q.follow_up}>
                    <div class="taskman-question-followup">Follow-up: {q.follow_up}</div>
                  </Show>
                </div>
              )}
            </For>
          </div>
        </Show>
        <div class="taskman-modal-actions">
          <Button variant="ghost" size="sm" onClick={() => props.onClose()}>
            {open().length > 0 ? 'Cancel' : 'Close'}
          </Button>
          <Show when={open().length > 0}>
            <Button
              variant="primary"
              size="sm"
              disabled={!allValid() || submitting()}
              onClick={() => void submit()}
            >
              {submitting() ? 'Sending…' : 'Send answers'}
            </Button>
          </Show>
        </div>
      </div>
    </div>
  );
}
