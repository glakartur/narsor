// The HTTP client of the control plane: the same routes the TUI calls
// (`docs/sources/narsor-owner-api-wire-reference.md`). Every call carries
// `Authorization: Bearer <token>`. Errors become `ApiError` with a `kind`
// the views can act on; a body is never parsed without a guard, because the
// server answers some errors with plain text or with nothing.

/** How long a read relayed through the runner may take. */
export const RELAYED_TIMEOUT_MS = 25_000;
/** How long any other call may take. */
export const DEFAULT_TIMEOUT_MS = 15_000;
/** How long an answer about the catalogue may take: narsor-web can load a complete version first. */
export const CATALOGUE_TIMEOUT_MS = 2 * 60_000;
/** How long a check for new versions may take (git fetches, and scripts run). */
export const CATALOGUE_CHECK_TIMEOUT_MS = 30 * 60_000;
/** The `Prefer` header of every request. */
export const PREFER_WAIT = 'wait=5';

/** A failed call. `kind` says what the views should do about it. */
export class ApiError extends Error {
  constructor({ status = 0, code = null, message = '', kind, retryAfterMs = null, fields = [] }) {
    super(message || code || (status ? `HTTP ${status}` : kind));
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.kind = kind;
    this.retryAfterMs = retryAfterMs;
    /** The fields that a refusal names: `[{ field, reason }]`. */
    this.fields = fields;
  }

  /** Whether the gateway is waking a sleeping instance (`503 instance_waking`). */
  get waking() {
    return this.status === 503 && this.code === 'instance_waking';
  }

  /** Whether a retry may help: the network, a timeout or the server failed. */
  get transient() {
    return this.kind === 'unavailable' || this.kind === 'server' || this.kind === 'degraded';
  }
}

/** The `kind` of an HTTP status that is not a success. */
export function kindOf(status) {
  if (status === 401) return 'unauthorized';
  if (status === 403) return 'forbidden';
  if (status === 404) return 'not_found';
  if (status === 409) return 'refused';
  if (status === 503) return 'degraded';
  if (status === 400 || status === 415 || status === 422) return 'request';
  return 'server';
}

/**
 * The delay a `Retry-After` value asks for, in milliseconds: whole seconds
 * only; an HTTP date or anything else gives `null`.
 */
export function retryAfterMs(value) {
  const text = String(value ?? '').trim();
  return /^\d+$/.test(text) ? Number(text) * 1000 : null;
}

/**
 * The error of a response with `status`, the raw `text` of its body and
 * its `Retry-After` header value.
 */
export function errorFrom(status, text, retryAfter = null) {
  let code = null;
  let message = '';
  let fields = [];
  const body = (text ?? '').trim();
  if (body) {
    try {
      const parsed = JSON.parse(body);
      if (parsed && typeof parsed === 'object') {
        code = typeof parsed.code === 'string' ? parsed.code : null;
        message = typeof parsed.message === 'string' ? parsed.message : '';
        if (Array.isArray(parsed.fields)) {
          fields = parsed.fields.filter((item) => typeof item?.field === 'string' && typeof item?.reason === 'string');
        }
      }
    } catch {
      message = body.slice(0, 500);
    }
  }
  return new ApiError({ status, code, message, kind: kindOf(status), retryAfterMs: retryAfterMs(retryAfter), fields });
}

/** A new idempotency key. */
export function idempotencyKey() {
  return crypto.randomUUID();
}

/** A new task id, as the TUI makes them: `task-<uuid without dashes>`. */
export function newTaskId() {
  return `task-${crypto.randomUUID().replaceAll('-', '')}`;
}

/**
 * Splits the text of an event stream into frames. Returns the complete
 * frames' `data` payloads and the incomplete rest, to be prefixed to the
 * next chunk. Comments (`:`) and other fields are skipped.
 */
export function splitFrames(buffer) {
  const normalized = buffer.replace(/\r\n?/g, '\n');
  const parts = normalized.split('\n\n');
  const rest = parts.pop();
  const payloads = [];
  for (const frame of parts) {
    const data = frame
      .split('\n')
      .filter((line) => line.startsWith('data:'))
      .map((line) => line.slice(line.startsWith('data: ') ? 6 : 5));
    if (data.length) payloads.push(data.join('\n'));
  }
  return { payloads, rest };
}

const path = encodeURIComponent;

/** The routes of a local narsor-web for the approval of the catalogue. */
const CATALOGUE = '/gateway/v1/catalog';

/** What an approval takes, as narsor-web reads it: one source alone, or everything except `without`. */
const selected = (without, only) => (only ? { only } : { without });

export class Api {
  /**
   * @param {string} base  the address the API is under, ending in `/`
   * @param {string} token the bearer token
   * @param {typeof fetch} fetchImpl
   */
  constructor(base, token, fetchImpl = globalThis.fetch.bind(globalThis)) {
    this.base = base;
    this.token = token;
    this.fetch = fetchImpl;
  }

  url(route, query) {
    const url = new URL(route.replace(/^\//, ''), this.base);
    for (const [key, value] of Object.entries(query ?? {})) {
      if (value !== undefined && value !== null) url.searchParams.set(key, String(value));
    }
    return url;
  }

  /** One call. Resolves to the parsed body (or `null`), rejects with `ApiError`. */
  async request(method, route, { query, body, timeoutMs = DEFAULT_TIMEOUT_MS, signal } = {}) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(new DOMException('timeout', 'TimeoutError')), timeoutMs);
    const onAbort = () => controller.abort(signal.reason);
    signal?.addEventListener('abort', onAbort, { once: true });
    // A gateway in front of a sleeping instance holds the request this long
    // while it wakes it, then answers `503 instance_waking`.
    const headers = { Authorization: `Bearer ${this.token}`, Accept: 'application/json', Prefer: PREFER_WAIT };
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    try {
      let response;
      try {
        response = await this.fetch(this.url(route, query), {
          method,
          headers,
          body: body === undefined ? undefined : JSON.stringify(body),
          signal: controller.signal,
          cache: 'no-store',
          credentials: 'omit',
          referrerPolicy: 'no-referrer',
        });
      } catch (error) {
        if (signal?.aborted) throw error;
        throw new ApiError({ kind: 'unavailable', message: error?.message ?? 'no network' });
      }
      const text = await response.text().catch(() => '');
      if (response.status >= 200 && response.status < 300) {
        if (!text.trim()) return null;
        try {
          return JSON.parse(text);
        } catch {
          throw new ApiError({ status: response.status, kind: 'server', message: 'the response is not JSON' });
        }
      }
      throw errorFrom(response.status, text, response.headers?.get?.('retry-after'));
    } finally {
      clearTimeout(timer);
      signal?.removeEventListener('abort', onAbort);
    }
  }

  get(route, query, options) {
    return this.request('GET', route, { ...options, query });
  }

  post(route, body, options) {
    return this.request('POST', route, { ...options, body });
  }

  // Identity and settings
  whoami() { return this.get('/auth/v1/whoami'); }
  /** Claims an instance without an owner with the code of the administrator. */
  claim(code) { return this.post('/auth/v1/claim', { claim_code: code }); }
  capabilities() { return this.get('/control/v1/capabilities'); }
  usage() { return this.get('/control/v1/usage'); }
  harness() { return this.get('/settings/agent-harness'); }
  setHarness(harness) { return this.request('PUT', '/settings/agent-harness', { body: { harness } }); }
  clearHarness() { return this.request('DELETE', '/settings/agent-harness'); }
  concurrencyLimit() { return this.get('/control/v1/concurrency-limit'); }
  setConcurrencyLimit(limit) { return this.request('PUT', '/control/v1/concurrency-limit', { body: { limit } }); }
  /** The task egress settings: the on/off state, the own entries and the entries of the catalog sets. */
  taskEgress() { return this.get('/control/v1/task-egress'); }
  /** Replaces the own settings: `{enabled, own_entries, revision}`, with the revision that was read. */
  setTaskEgress(request) { return this.request('PUT', '/control/v1/task-egress', { body: request }); }
  /** The blocked attempts of the instance, or of one task, the latest first. */
  taskEgressAttempts(taskId, signal) { return this.get('/control/v1/task-egress/attempts', { task: taskId }, { signal }); }

  // Tasks
  tasks(archived = false) { return this.get('/control/v1/tasks', { archived }); }
  task(taskId) { return this.get(`/control/v1/tasks/${path(taskId)}`); }
  /** The task with its environment compared with the catalogue: costs the server a catalogue read. */
  /** A new task's launch built from the task and the current catalogue, or a refusal with the reason. */
  cloneDraft(taskId, signal) { return this.get(`/control/v1/tasks/${path(taskId)}/clone-draft`, undefined, { signal }); }
  createTask(request) { return this.post('/control/v1/tasks', request); }
  command(taskId, command, expectedGeneration, key = idempotencyKey()) {
    return this.post(`/control/v1/tasks/${path(taskId)}/commands`, {
      command, idempotency_key: key, expected_generation: expectedGeneration,
    });
  }
  move(taskId, target, expectedGeneration) {
    return this.post(`/control/v1/tasks/${path(taskId)}/move`, { target, expected_generation: expectedGeneration });
  }
  input(taskId, pendingInputId, delivery, key = idempotencyKey()) {
    return this.post(`/control/v1/tasks/${path(taskId)}/input`, {
      pending_input_id: pendingInputId, idempotency_key: key, delivery,
    });
  }
  operatorCommand(taskId, command, expectedGeneration, key = idempotencyKey()) {
    return this.post(`/control/v1/tasks/${path(taskId)}/operator-commands`, {
      ...command, idempotency_key: key, expected_generation: expectedGeneration,
    });
  }
  refreshEnvironment(taskId, expectedGeneration) {
    return this.post(`/control/v1/tasks/${path(taskId)}/refresh-environment`, { expected_generation: expectedGeneration });
  }
  comment(taskId, text, expectedGeneration, key = idempotencyKey()) {
    return this.post(`/control/v1/tasks/${path(taskId)}/comment`, {
      text, idempotency_key: key, expected_generation: expectedGeneration,
    });
  }

  // Task reads relayed through the runner
  timeline(taskId, signal) {
    return this.get(`/control/v1/tasks/${path(taskId)}/timeline`, undefined, { signal, timeoutMs: RELAYED_TIMEOUT_MS });
  }
  conversation(taskId, attemptId, from, signal, byteBudget) {
    return this.get(
      `/control/v1/tasks/${path(taskId)}/attempts/${path(attemptId)}/conversation`,
      { from, byte_budget: byteBudget },
      { signal, timeoutMs: RELAYED_TIMEOUT_MS },
    );
  }
  executionEvents(taskId, after, limit, signal) {
    return this.get(`/control/v1/tasks/${path(taskId)}/execution-events`, { after, limit }, { signal, timeoutMs: RELAYED_TIMEOUT_MS });
  }
  executionState(taskId, signal) {
    return this.get(`/control/v1/tasks/${path(taskId)}/execution-state`, undefined, { signal, timeoutMs: RELAYED_TIMEOUT_MS });
  }
  /** The conductor's state with the chat of `thread` (the main thread when omitted). */
  conductor(taskId, after, limit, signal, thread) {
    return this.get(`/control/v1/tasks/${path(taskId)}/conductor`, { after, limit, thread }, { signal, timeoutMs: RELAYED_TIMEOUT_MS });
  }

  // Workflows and repositories
  workflows() { return this.get('/control/v1/workflows'); }
  repositories() { return this.get('/control/v1/repositories'); }
  branches(id) { return this.get(`/control/v1/repositories/${path(id)}/branches`); }

  // The automation queues (R23): read only, since automations and queues
  // are files of the catalogue.
  observerQueues() { return this.get('/control/v1/observer-queues'); }
  observerQueue(queue) { return this.get(`/control/v1/observer-queues/${path(queue)}`); }

  /** The approved catalogue: its versions, and the manifest of the active one. */
  approvedCatalogue() { return this.get('/control/v1/catalogue'); }

  // The approval of the catalogue, answered by a local narsor-web itself
  // (`404` in the passthrough mode). A request names what the page showed,
  // so narsor-web refuses it when something else is there by now.
  /**
   * The state, with what an approval would do that leaves out the choices `without`, or that takes
   * the source `only` alone.
   */
  catalogue(without = [], only = null) {
    const query = { without: without.length ? without.join(',') : undefined, only: only ?? undefined };
    return this.get(CATALOGUE, query, { timeoutMs: CATALOGUE_TIMEOUT_MS });
  }
  /** Only whether a check runs. */
  catalogueStatus() { return this.get(`${CATALOGUE}/status`); }
  catalogueJob() { return this.get(`${CATALOGUE}/job`); }
  /** What a new task must say about the folder, or `null`. */
  folderNote() { return this.get(`${CATALOGUE}/note`); }
  /** The branches of a repository that a catalog set registered. */
  setBranches(repository) { return this.get(`${CATALOGUE}/branches`, { repository }, { timeoutMs: RELAYED_TIMEOUT_MS }); }
  /** One action below the catalogue routes. */
  change(action, body = {}, timeoutMs = CATALOGUE_TIMEOUT_MS) {
    return this.post(`${CATALOGUE}/${action}`, body, { timeoutMs });
  }
  acceptAddress({ known, now }) { return this.change('address', { known, now }); }
  /** A check of everything, or of the source `source` alone (`own` or the prefix of a set). */
  checkCatalogue(source = null) {
    return this.post(`${CATALOGUE}/check`, {}, { timeoutMs: CATALOGUE_CHECK_TIMEOUT_MS, query: { source: source ?? undefined } });
  }
  agree(without, consents, only = null) { return this.change('consents', { ...selected(without, only), consents }); }
  skipUpstream(proposal, without, choice) { return this.change('skip', { proposal, without, choice }); }
  approve(proposal, without, consents, only = null) {
    return this.change('approve', { proposal, ...selected(without, only), consents });
  }
  cancelApproval() { return this.change('cancel'); }
  sendUnsent(builtAt) { return this.change('unsent/send', { built_at: builtAt }); }
  discardUnsent(builtAt) { return this.change('unsent/discard', { built_at: builtAt }); }
  mergeCatalogue() { return this.change('merge'); }
  downloadCatalogue() { return this.change('download'); }
  createExample() { return this.change('example'); }
  resolveConflict(item) { return this.change('resolve', { item }); }
  restorePreview() { return this.get(`${CATALOGUE}/restore`, undefined, { timeoutMs: CATALOGUE_TIMEOUT_MS }); }
  restoreVersion(expected) { return this.change('restore', { expected }); }
  /** Both change only the folder; the change waits for an approval. */
  addRepository(body) { return this.change('repositories', body); }
  removeRepository(id) { return this.request('DELETE', `${CATALOGUE}/repositories/${path(id)}`); }

  // The editor of a catalog set. `form` is `{ prefix, url, ref?, file, credentials, local_files }`.
  /** The form of the set `prefix`, or of a new set when `prefix` is omitted. */
  openSet(prefix = null) { return this.change('sets/open', prefix ? { prefix } : {}); }
  /** The slots and secrets of the set file, or the consent that the fetch waits for. */
  readSet(form, isNew) { return this.change('sets/read', { form, is_new: isNew }); }
  consentSet(form, consent) { return this.change('sets/consent', { form, consent }); }
  saveSet(form, isNew, stamp) { return this.change('sets/save', { form, is_new: isNew, stamp }); }
  /** Sends the value of a secret to the instance. The value goes only into the body of this request. */
  setSecret(runtime, name, value) {
    return this.request('PUT', `${CATALOGUE}/secrets/${path(runtime)}/${path(name)}`, { body: { value }, timeoutMs: CATALOGUE_TIMEOUT_MS });
  }

  /**
   * The event stream from `cursor`: an async generator of envelopes
   * `{cursor, event}`. It ends when the server ends the stream; it throws
   * `ApiError` when the stream cannot open.
   */
  async *streamEvents(cursor, signal) {
    let response;
    try {
      response = await this.fetch(this.url('/control/v1/events/stream', { cursor: cursor ?? '' }), {
        headers: { Authorization: `Bearer ${this.token}`, Accept: 'text/event-stream', Prefer: PREFER_WAIT },
        signal,
        cache: 'no-store',
        credentials: 'omit',
        referrerPolicy: 'no-referrer',
      });
    } catch (error) {
      if (signal?.aborted) return;
      throw new ApiError({ kind: 'unavailable', message: error?.message ?? 'no network' });
    }
    if (response.status !== 200) {
      throw errorFrom(response.status, await response.text().catch(() => ''), response.headers?.get?.('retry-after'));
    }
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let rest = '';
    try {
      for (;;) {
        let chunk;
        try {
          chunk = await reader.read();
        } catch (error) {
          if (signal?.aborted) return;
          throw new ApiError({ kind: 'unavailable', message: error?.message ?? 'stream interrupted' });
        }
        if (chunk.done) return;
        const split = splitFrames(rest + decoder.decode(chunk.value, { stream: true }));
        rest = split.rest;
        for (const payload of split.payloads) {
          let envelope;
          try {
            envelope = JSON.parse(payload);
          } catch {
            continue;
          }
          if (envelope && typeof envelope.cursor === 'string') yield envelope;
        }
      }
    } finally {
      reader.cancel().catch(() => {});
    }
  }
}
