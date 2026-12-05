// *Conductor*: what the conductor does now, its chat, its proposals and its
// decisions. Every action goes through `POST …/operator-commands`.

import { idempotencyKey } from '../../api.js';
import { html, useState } from '../../lib.js';
import { clock } from '../../text.js';
import { useRead } from '../read.js';

const PURPOSE = {
  choose_output: 'chooses the step result',
  choose_output_after_reprompt: 'chooses the result after a repeated question',
  answer_agent_question: 'answers the agent question',
  diagnose_failure: 'diagnoses the failure',
  reply_to_chat: 'replies to the message',
  summarize_gate: 'summarises the gate',
  generate_title: 'sets the title',
  decide_fork: 'decides the fork',
};

const KIND_LABEL = {
  operation: 'operation',
  notice: 'notice',
};

/** The tag after the time for an entry that is not a plain message. */
export function kindLabel(kind) {
  if (kind === 'message') return '';
  if (kind in KIND_LABEL) return KIND_LABEL[kind];
  // A kind a newer server wrote ('unknown' from this protocol, or a raw name).
  return KNOWN_KINDS.has(kind) ? kind : 'unknown entry kind';
}

const KNOWN_KINDS = new Set(['error', 'decision', 'proposal']);

/** One step-profile or variable change of an operation, as a line. */
function changeLine(change) {
  if (typeof change?.step === 'string') {
    const clamped = change.clamped === true;
    const parts = [['model', 'tier'], ['effort', 'effort']].flatMap(([field, label]) => {
      const from = change.from?.[field];
      const to = change.to?.[field];
      const asked = change.requested?.[field] ?? to;
      if (asked === from && to === from) return [];
      const clamp = clamped && to !== asked ? ` (clamped to ${to ?? 'default'})` : '';
      return [`${label} ${from ?? 'default'} -> ${asked ?? 'default'}${clamp}`];
    });
    return `${change.step}: ${parts.length ? parts.join('; ') : 'no change'}`;
  }
  if (typeof change?.variable === 'string') {
    const show = (value) => (value === undefined || value === null ? 'unset' : JSON.stringify(value));
    return `${change.variable}: ${show(change.from)} -> ${show(change.to)}`;
  }
  return null;
}

/**
 * The text of a chat entry. An operation shows its changes from the
 * payload; every other entry, and an operation whose payload this version
 * does not read, shows its `text`.
 */
export function entryText(entry) {
  const p = entry.payload;
  if (entry.kind !== 'operation' || typeof p?.operation !== 'string' || typeof p?.status !== 'string') {
    return entry.text;
  }
  const status = p.status === 'queued' ? 'queued until the running step ends' : p.status;
  const changes = (Array.isArray(p.changes) ? p.changes : []).map(changeLine).filter(Boolean);
  if (changes.length === 0) {
    return p.message ? `${p.operation}: ${status}. ${p.message}` : `${p.operation}: ${status}`;
  }
  return [`${p.operation}: ${status}`, ...changes.map((line) => `  ${line}`)].join('\n');
}

/**
 * The id of the main chat thread. It mirrors the server's main thread id
 * (`MAIN_THREAD_ID` in `narsor_protocol::controller`).
 */
const MAIN = 'main';
/** The choice of the thread selector that starts a new thread. */
export const NEW_CHAT = ':new';

/**
 * The operator command that sends `text` to the chat thread `choice`: the
 * main thread, a listed thread, or a new one (`NEW_CHAT`), which gets its
 * id here so the tab can show it next. `created` is that id. A runner
 * that lists no threads does not know them and would write the message in
 * the main thread: it gets a message to the main thread, as before threads.
 *
 * `pending` (`{ id, text, key }`) is a new thread whose send got no answer:
 * the control plane may have taken it. The same text sent to a new chat
 * again reuses its id and its idempotency key, so the control plane starts
 * the thread once. A pending thread the view lists already is not reused.
 * `key` is the idempotency key to send with; null for a fresh one.
 */
export function chatCommand(text, choice, threads, pending = null) {
  const body = { kind: 'conductor_chat', text };
  if (!threads?.length || choice === MAIN) return { body, created: null, key: null };
  if (choice === NEW_CHAT) {
    const again = pending?.text === text && !threads.some((t) => t.id === pending.id);
    const created = again ? pending.id : crypto.randomUUID();
    const key = again ? pending.key : idempotencyKey();
    return { body: { ...body, thread_id: created, new_thread: true }, created, key };
  }
  return { body: { ...body, thread_id: choice }, created: null, key: null };
}

export function Conductor({ store, task }) {
  const api = store.api;
  // The chat thread chosen in the selector. A new chat reads the main
  // thread's state but shows no chat until its first message.
  const [thread, setThread] = useState(MAIN);
  const reading = thread === MAIN || thread === NEW_CHAT ? MAIN : thread;
  // The answer is kept with the thread it was read for: the chat of the
  // thread chosen before does not show under a new choice.
  const { data: read, error, loading } = useRead(
    async (signal) => ({
      thread: reading,
      answer: await api.conductor(task.task_id, 0, undefined, signal, reading === MAIN ? undefined : reading),
    }),
    `${task.task_id}:${task.revision}:${reading}`,
  );
  const data = read?.answer;
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);
  // The new thread of a send that got no answer: a retry of the same text
  // starts it under the same id and key (see `chatCommand`).
  const [pending, setPending] = useState(null);

  const command = (body, success, key) => store.mutate(
    (client) => client.operatorCommand(task.task_id, body, task.generation, key ?? undefined),
    { success, failure: 'conductor: rejected' },
  );

  const send = async (event) => {
    event.preventDefault();
    const value = text.trim();
    if (!value) return;
    const { body, created, key } = chatCommand(value, thread, data?.conductor?.threads, pending);
    if (created) setPending({ id: created, text: value, key });
    setSending(true);
    try {
      const result = await command(body, created ? 'new chat started' : 'message sent to the conductor', key);
      if (result !== undefined) {
        setText('');
        setPending(null);
        if (created) setThread(created);
      }
    } catch {
      /* the text stays */
    } finally {
      setSending(false);
    }
  };

  if (data?.status === 'unavailable') {
    return html`<p class="tab-note muted">conductor unavailable: ${data.message || data.reason}</p>`;
  }
  const view = data?.conductor;
  // A runner that lists no threads does not know them: no selector, and
  // the tab shows the main chat as before threads.
  const threads = view?.threads ?? [];
  const others = threads.filter((t) => t.id !== MAIN);
  // A thread just started may not be listed until the runner has it.
  const unlisted = thread !== MAIN && thread !== NEW_CHAT && !others.some((t) => t.id === thread);
  const current = read?.thread === reading;
  const chat = thread === NEW_CHAT || !current ? [] : (view?.chat ?? []);
  return html`<div class="conductor">
    ${error && html`<p class="tab-note role-attention">${error}</p>`}
    ${!view && loading && html`<p class="empty">loading…</p>`}
    ${view && html`
      <div class="conductor-status">
        <span class="role-calm">⚡ ${view.harness ?? 'conductor'}</span>
        ${view.available === false && html`<span class="muted"> · unavailable: ${view.unavailable_reason ?? ''}</span>`}
        ${(view.working ?? []).filter((w) => w.running).map((w) => html`<span class="role-live"> · ${PURPOSE[w.purpose] ?? w.purpose}…</span>`)}
      </div>

      ${view.failure && html`
        <section class="card">
          <h3 class=${view.failure.outcome?.kind === 'retried' ? 'role-done' : 'role-problem'}>Step failure ${view.failure.state_id}</h3>
          <pre class="msg-text">${view.failure.reason}</pre>
          ${view.failure.outcome?.kind === 'diagnosed' && html`<p><strong>Diagnosis:</strong></p><pre class="msg-text">${view.failure.outcome.diagnosis}</pre>`}
          ${view.failure.outcome?.kind === 'unanswered' && html`<p class="muted">the conductor did not answer: ${view.failure.outcome.error}</p>`}
          ${view.failure.outcome?.kind === 'retried' && html`<p class="muted">retried${view.failure.outcome.note ? `: ${view.failure.outcome.note}` : ''}</p>`}
        </section>`}

      ${(view.proposals ?? []).length > 0 && html`
        <section>
          <h3>Proposals</h3>
          ${view.proposals.map((proposal) => html`
            <div class="card" key=${proposal.proposal_id}>
              <div class="muted small-text">${clock(proposal.at)} · ${proposal.record?.proposal?.kind ?? ''} · ${proposal.record?.confidence ?? ''} · ${proposal.state}</div>
              <pre class="msg-text">${proposal.text}</pre>
              ${proposal.record?.rationale && html`<p class="muted small-text">${proposal.record.rationale}</p>`}
              ${proposal.state === 'pending' && html`
                <div class="buttons">
                  <button class="primary" onClick=${() => command({ kind: 'confirm_proposal', proposal_id: proposal.proposal_id }, 'proposal confirmed').catch(() => {})}>Confirm</button>
                  <button onClick=${() => command({ kind: 'reject_proposal', proposal_id: proposal.proposal_id }, 'proposal rejected').catch(() => {})}>Reject</button>
                </div>`}
            </div>`)}
        </section>`}

      ${(view.decisions ?? []).length > 0 && html`
        <section>
          <h3>Decisions</h3>
          ${view.decisions.map((decision) => html`
            <div class="card" key=${decision.decision_id}>
              <div class="muted small-text">${clock(decision.at)} · ${decision.kind} · ${decision.state_id ?? ''} · ${decision.confidence}${decision.undone ? ' · undone' : ''}</div>
              <pre class="msg-text">${decision.text}</pre>
              ${decision.rationale && html`<p class="muted small-text">${decision.rationale}</p>`}
              ${decision.undoable && !decision.undone && html`
                <button onClick=${() => command({ kind: 'undo_decision', decision_id: decision.decision_id }, 'decision undone').catch(() => {})}>Undo</button>`}
            </div>`)}
        </section>`}

      <section>
        <h3>Chat</h3>
        ${threads.length > 0 && html`
          <select aria-label="Chat thread with the conductor" value=${thread}
            onChange=${(event) => setThread(event.currentTarget.value)}>
            <option value=${NEW_CHAT}>+ new chat</option>
            <option value=${MAIN}>main chat</option>
            ${unlisted && html`<option value=${thread}>new chat</option>`}
            ${others.map((t) => html`<option value=${t.id} key=${t.id}>${t.title || t.id} · ${clock(t.last_activity)}</option>`)}
          </select>`}
        <div class="chat">
          ${thread === NEW_CHAT && html`<p class="muted">new chat: the first message sets its title</p>`}
          ${thread !== NEW_CHAT && !current && loading && html`<p class="muted">loading…</p>`}
          ${thread !== NEW_CHAT && current && chat.length === 0 && html`<p class="muted">no messages</p>`}
          ${chat.map((entry) => html`
            <div class=${`msg ${entry.author === 'operator' ? 'msg-user' : 'msg-agent'}${entry.kind === 'error' ? ' error' : ''}`} key=${entry.id}>
              <div class="msg-head">${entry.author === 'operator' ? 'You' : 'conductor ⚡'} <span class="muted">· ${clock(entry.at)}${kindLabel(entry.kind) ? ` · ${kindLabel(entry.kind)}` : ''}</span></div>
              <pre class="msg-text">${entryText(entry)}</pre>
            </div>`)}
        </div>
      </section>`}

    <form class="composer" onSubmit=${send}>
      <textarea rows="2" placeholder="Write to the conductor…" aria-label="Message to the conductor" value=${text}
        onInput=${(event) => setText(event.currentTarget.value)}
        onKeyDown=${(event) => { if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) send(event); }}></textarea>
      <button type="submit" class="primary" disabled=${sending || !text.trim() || view?.available === false}
        title=${view?.available === false ? 'the conductor is unavailable' : 'Ctrl+Enter'}>Send</button>
    </form>
  </div>`;
}
