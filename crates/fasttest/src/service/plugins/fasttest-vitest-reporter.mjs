// fasttest vitest reporter plugin (ADR-017, P5).
//
// Loaded only on request (`--plugin`): fasttest adds this module
// alongside the default reporter (`--reporter=<this file>`), writes
// JSONL (one JSON object per line, fs.appendFileSync == O_APPEND)
// to $FASTTEST_PLUGIN_JSONL inside the run dir, and never lets it
// touch repo paths (no `.vitest/json/output.json`).
//
// Records:
// - hello {"type":"hello","phase":"init","version":1,"plugin":"fasttest-vitest-reporter"}
// - test  {"type":"test","phase":"call","file":"tests/x.test.js",
//          "suite":["math"],"name":"adds","status":"passed",
//          "duration_ms":1.2,"failure_messages":[]}
// - collection_error {"type":"collection_error","file":...,"message":...}
//
// Every hook is best-effort (try/catch): a reporter failure must
// never change the test run itself. API differences across vitest
// versions are handled defensively: results are read from
// `task.result` (vitest >=3 TestCase wraps the task) with a plain
// `result` fallback, and final states are flushed at module/run
// end because `onTestCaseResult` fires before `result` settles on
// vitest 5 (verified live against vitest 5.1.2).

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const OUT =
  process.env.FASTTEST_PLUGIN_JSONL ||
  path.join(path.dirname(fileURLToPath(import.meta.url)), 'fasttest-plugin.jsonl');

function emit(rec) {
  try {
    rec.plugin = rec.plugin || 'fasttest-vitest-reporter';
    fs.appendFileSync(OUT, JSON.stringify(rec) + '\n');
  } catch {}
}

function suiteOf(testCase) {
  const names = [];
  let p = testCase && testCase.parent;
  while (p && p.type === 'suite') {
    names.unshift(p.name);
    p = p.parent;
  }
  return names;
}

function relModule(testCase, modulesById) {
  const mod =
    (testCase.module && modulesById.get(String(testCase.module.id))) ||
    testCase.module ||
    testCase.task?.file;
  return (
    mod?.relativeModuleId ||
    mod?.filepath ||
    mod?.id ||
    ''
  );
}

function statusOf(task) {
  const r = (task && task.result) || {};
  if (r.state === 'pass') return 'passed';
  if (r.state === 'fail') return 'failed';
  if (r.state === 'skip') return 'skipped';
  if (r.state === 'todo') return 'todo';
  if (task && task.mode === 'skip') return 'skipped';
  if (task && task.mode === 'todo') return 'todo';
  return null;
}

export default class FasttestVitestReporter {
  constructor() {
    this.cases = new Map();
    this.emitted = new Set();
    this.modulesById = new Map();
    this.startedModules = [];
    this.flushedRunEnd = false;
  }

  onInit() {
    emit({ type: 'hello', phase: 'init', version: 1 });
  }

  onTestRunStart(modules) {
    try {
      for (const m of modules || []) {
        this.startedModules.push(m);
        if (m && m.id != null) this.modulesById.set(String(m.id), m);
      }
    } catch {}
  }

  onTestModuleStart(m) {
    try {
      if (m && m.id != null && !this.modulesById.has(String(m.id))) {
        this.modulesById.set(String(m.id), m);
        this.startedModules.push(m);
      }
    } catch {}
  }

  onTestCaseResult(testCase) {
    try {
      if (testCase && testCase.id != null) this.cases.set(String(testCase.id), testCase);
    } catch {}
  }

  emitCase(testCase, final) {
    try {
      const key = String(testCase.id);
      if (this.emitted.has(key)) return;
      const task = testCase.task || testCase;
      const status = statusOf(task);
      if (!status && !final) return; // result not settled yet
      const r = task.result || {};
      const errors = Array.isArray(r.errors) ? r.errors : [];
      emit({
        type: 'test',
        phase: 'call',
        file: String(relModule(testCase, this.modulesById)),
        suite: suiteOf(testCase),
        name: String(testCase.name ?? ''),
        status: status || 'pending',
        duration_ms: typeof r.duration === 'number' ? r.duration : null,
        failure_messages: errors.map((e) => String(e?.stack || e?.message || e)),
      });
      this.emitted.add(key);
    } catch {}
  }

  flushModule(moduleId) {
    for (const tc of this.cases.values()) {
      if (String(tc.module?.id) === String(moduleId)) this.emitCase(tc, false);
    }
  }

  onTestModuleEnd(m) {
    try {
      if (m && m.id != null) this.flushModule(m.id);
    } catch {}
  }

  collectionErrors(modules) {
    try {
      const seen = new Set();
      for (const tc of this.cases.values()) {
        if (tc.module?.id != null) seen.add(String(tc.module.id));
      }
      const all = modules && modules.length ? modules : this.startedModules;
      for (const m of all || []) {
        try {
          if (m && m.id != null) this.modulesById.set(String(m.id), m);
          // A module that produced test cases is never a collection
          // error (its suite task also carries child failures).
          // Only a module with zero cases and a failed suite task
          // (broken import) is a collection failure, mirroring the
          // JSON path's empty-`assertionResults` suite handling.
          if (m && m.id != null && seen.has(String(m.id))) continue;
          const taskResult = m?.task?.result || m?.result || {};
          const errs = Array.isArray(taskResult.errors) ? taskResult.errors : [];
          if (errs.length > 0 || taskResult.state === 'fail') {
            emit({
              type: 'collection_error',
              phase: 'collection',
              file: String(m.relativeModuleId || m.filepath || m.id || ''),
              message: errs.map((e) => String(e?.stack || e?.message || e)).join('\n') || 'suite failed before any test ran',
            });
          }
        } catch {}
      }
    } catch {}
  }

  onTestRunEnd(modules) {
    try {
      for (const tc of this.cases.values()) this.emitCase(tc, true);
      this.collectionErrors(modules);
      this.flushedRunEnd = true;
    } catch {}
  }

  // Older vitest (<=2): onFinished receives file results directly.
  onFinished(files) {
    try {
      if (this.cases.size > 0 || this.flushedRunEnd) return;
      const walk = (tasks, file, suite) => {
        for (const t of tasks || []) {
          if (t.type === 'test') {
            const r = t.result || {};
            const errors = Array.isArray(r.errors) ? r.errors : [];
            emit({
              type: 'test',
              phase: 'call',
              file: String(file),
              suite: [...suite],
              name: String(t.name ?? ''),
              status: statusOf(t) || 'pending',
              duration_ms: typeof r.duration === 'number' ? r.duration : null,
              failure_messages: errors.map((e) => String(e?.stack || e?.message || e)),
            });
          } else if (t.tasks) {
            walk(t.tasks, file, [...suite, String(t.name ?? '')]);
          }
        }
      };
      for (const f of files || []) {
        walk(f.tasks, f.filepath || f.name || '', []);
      }
      this.flushedRunEnd = true;
    } catch {}
  }
}
