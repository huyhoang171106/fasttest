// fasttest jest reporter plugin (ADR-017, P5).
//
// Loaded only on request (`--plugin`): fasttest adds this module
// alongside the default reporter (`--reporters=<this file>`; jest
// accumulates repeated --reporters flags, verified live on jest
// 29.7.0) and writes JSONL (one JSON object per line,
// fs.appendFileSync == O_APPEND) to $FASTTEST_PLUGIN_JSONL inside
// the run dir.
//
// Records:
// - hello {"type":"hello","phase":"init","version":1,"plugin":"fasttest-jest-reporter"}
// - test  {"type":"test","phase":"call","file":"<abs path>",
//          "suite":["other"],"name":"jest ok","status":"passed",
//          "duration_ms":2,"failure_messages":[]}
// - collection_error {"type":"collection_error","file":...,"message":...}
//
// `onTestResult` streams one event batch per test file as suites
// finish. Every hook is best-effort (try/catch): a reporter failure
// must never change the test run itself.

const fs = require('node:fs');
const path = require('node:path');

const OUT =
  process.env.FASTTEST_PLUGIN_JSONL || path.join(__dirname, 'fasttest-plugin.jsonl');

function emit(rec) {
  try {
    rec.plugin = rec.plugin || 'fasttest-jest-reporter';
    fs.appendFileSync(OUT, JSON.stringify(rec) + '\n');
  } catch {}
}

class FasttestJestReporter {
  constructor() {
    emit({ type: 'hello', phase: 'init', version: 1 });
  }

  onRunStart() {}

  onTestStart() {}

  onTestResult(_test, testResult) {
    try {
      if (!testResult) return;
      const assertions = Array.isArray(testResult.testResults) ? testResult.testResults : [];
      if (assertions.length === 0 && testResult.status === 'failed') {
        emit({
          type: 'collection_error',
          phase: 'collection',
          file: String(testResult.testFilePath || ''),
          message: String(testResult.failureMessage || 'suite failed before any test ran'),
        });
        return;
      }
      for (const a of assertions) {
        emit({
          type: 'test',
          phase: 'call',
          file: String(testResult.testFilePath || ''),
          suite: Array.isArray(a.ancestorTitles) ? a.ancestorTitles.map(String) : [],
          name: String(a.title ?? ''),
          status: String(a.status || 'pending'),
          duration_ms: typeof a.duration === 'number' ? a.duration : null,
          failure_messages: Array.isArray(a.failureMessages) ? a.failureMessages.map(String) : [],
        });
      }
    } catch {}
  }

  onRunComplete() {}
}

module.exports = FasttestJestReporter;
