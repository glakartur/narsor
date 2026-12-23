// The HTTP client of the control plane: the same routes the TUI calls
// (`docs/sources/narsor-owner-api-wire-reference.md`). Every call carries
// `Authorization: Bearer <token>`. Errors become `ApiError` with a `kind`
// the views can act on; a body is never parsed without a guard, because the
// server answers some errors with plain text or with nothing.

/** How long a read relayed through the runner may take. */
export const RELAYED_TIMEOUT_MS = 25_000;
/** How long any other call may take. */
export const DEFAULT_TIMEOUT_MS = 15_000;
/** How long a manual task image check may take (its version scripts run). */
export const TASK_IMAGE_CHECK_TIMEOUT_MS = 10 * 60_000;
/** The `Prefer` header of every request. */
export const PREFER_WAIT = 'wait=5';

/** A failed call. `kind` says what the views should do about it. */
export class ApiError extends Error {
  constructor({ status = 0, code = null, message = '', kind, retryAfterMs = null }) {
    super(message || code || (status ? `HTTP ${status}` : kind));
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.kind = kind;
    this.retryAfterMs = retryAfterMs;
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
  const body = (text ?? '').trim();
  if (body) {
    try {
      const parsed = JSON.parse(body);
      if (parsed && typeof parsed === 'object') {
        code = typeof parsed.code === 'string' ? parsed.code : null;
        message = typeof parsed.message === 'string' ? parsed.message : '';
      }
    } catch {
      message = body.slice(0, 500);
    }
  }
  return new ApiError({ status, code, message, kind: kindOf(status), retryAfterMs: retryAfterMs(retryAfter) });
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
  addRepository(body) { return this.post('/control/v1/repositories', body); }
  removeRepository(id) { return this.request('DELETE', `/control/v1/repositories/${path(id)}`); }
  branches(id) { return this.get(`/control/v1/repositories/${path(id)}/branches`); }

  // The automation queues (R23): read only, since automations and queues
  // are files of the catalogue.
  observerQueues() { return this.get('/control/v1/observer-queues'); }
  observerQueue(queue) { return this.get(`/control/v1/observer-queues/${path(queue)}`); }

  // The shared catalog sets of the owner. An update does not wait for the
  // fetch: the answer is the list, with the sets `requested` or `updating`.
  catalogSets() { return this.get('/control/v1/catalog-sets'); }
  /** Asks for an update of the set `prefix`, or of every set when it is `null`. */
  updateCatalogSets(prefix = null) {
    return this.post('/control/v1/catalog-sets/update', prefix ? { prefix } : {});
  }
  /** Asks for a local check of `catalog-sets.yaml` now: no git update of a set that is not due. */
  checkCatalogSets() { return this.post('/control/v1/catalog-sets/check', {}); }

  // The image check of a local narsor-web, answered by narsor-web itself:
  // `route` is `task-image` (the runner) or `automation-image`. The POST
  // routes take no parameters.
  taskImage(route) { return this.get(`/gateway/v1/${route}`); }
  checkTaskImage(route) { return this.request('POST', `/gateway/v1/${route}/check`, { timeoutMs: TASK_IMAGE_CHECK_TIMEOUT_MS }); }
  buildTaskImage(route) { return this.request('POST', `/gateway/v1/${route}/build`); }
  skipTaskImage(route) { return this.request('POST', `/gateway/v1/${route}/skip`); }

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
