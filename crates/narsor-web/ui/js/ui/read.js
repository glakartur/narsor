// Reads of the details of one task: started again when a key changes (the
// task, its revision), cancelled when the view goes away. A runner that does
// not answer (503) or a reader that is starting (409) is a note in the tab,
// not an error of the connection.

import { html, useEffect, useRef, useState } from '../lib.js';
import { refusalReason } from '../store.js';

export const RUNNER_SILENT = 'the runner does not answer. Narsor will try again at the next change';
const READER_RETRY_MS = 1500;

/** A text for a failed detail read. */
export function readError(error) {
  if (error?.kind === 'degraded') return RUNNER_SILENT;
  if (error?.kind === 'unavailable') return 'no connection to the server';
  if (error?.code === 'conversation_unavailable') return 'the conversation is not available now';
  return error?.message || String(error);
}

/**
 * `load(signal, previous)` runs when `key` changes. Returns
 * `{data, error, loading}`; the last data stays while a new read runs.
 */
export function useRead(load, key) {
  const [result, setResult] = useState({ data: null, error: null, loading: true });
  const latest = useRef(load);
  latest.current = load;
  const dataRef = useRef(null);
  useEffect(() => {
    const controller = new AbortController();
    let timer = null;
    const run = async () => {
      setResult((old) => ({ ...old, loading: true }));
      try {
        const data = await latest.current(controller.signal, dataRef.current);
        if (controller.signal.aborted) return;
        dataRef.current = data;
        setResult({ data, error: null, loading: false });
      } catch (error) {
        if (controller.signal.aborted) return;
        if (error?.code === 'conversation_reader_starting') {
          timer = setTimeout(run, READER_RETRY_MS);
          return;
        }
        setResult((old) => ({ data: old.data, error: readError(error), loading: false }));
      }
    };
    run();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [key]);
  return result;
}

/** Resets cached data when the task changes (the key of `useRead` includes the task id). */
export function useTaskKey(task, extra = '') {
  return `${task.task_id}:${task.revision}:${extra}`;
}

/**
 * Runs `load()` when `deps` change. Returns `[{loading, data, error}, reload]`;
 * the last data stays while a reload runs.
 */
export function useLoad(load, deps = []) {
  const [state, setState] = useState({ loading: true });
  const reload = () => {
    setState((old) => ({ ...old, loading: true }));
    load().then((data) => setState({ data }), (error) => setState({ error: error?.message || String(error) }));
  };
  useEffect(reload, deps);
  return [state, reload];
}

/**
 * `load()` again whenever `key` changes; the last data stays while a new
 * read runs, so a refresh does not blank the page. Returns
 * `[{data, error, loading}, set]`; `set` puts in data that came another way
 * (the answer of a change).
 */
export function useLoaded(load, key) {
  const [result, setResult] = useState({ data: null, error: null, loading: true });
  const latest = useRef(load);
  latest.current = load;
  useEffect(() => {
    let live = true;
    setResult((old) => ({ ...old, loading: true }));
    latest.current().then(
      (data) => { if (live) setResult({ data, error: null, loading: false }); },
      (error) => { if (live) setResult((old) => ({ data: old.data, error, loading: false })); },
    );
    return () => { live = false; };
  }, [key]);
  return [result, setResult];
}

/** The spinner beside a page title while a page that has data reads again. */
export function Spinner({ read }) {
  return read.loading && read.data ? html` <span class="spinner" aria-hidden="true">⠋</span>` : '';
}

/** The read state of a page: loading, or the refusal of the read. */
export function ReadState({ read }) {
  return html`
    ${read.loading && !read.data && html`<p class="muted">loading…</p>`}
    ${read.error && html`<p class="role-problem">${refusalReason(read.error)}</p>`}`;
}
