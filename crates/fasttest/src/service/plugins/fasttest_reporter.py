"""fasttest pytest reporter plugin (ADR-017, P5).

Loaded only on request (`--plugin`): fasttest appends this file's
directory to PYTHONPATH (never prepends, so repo modules win) and
adds `-p fasttest_reporter` via PYTEST_ADDOPTS. Records are JSONL
written with O_APPEND + one os.write per line, which is safe under
pytest-xdist (workers and the controller append whole lines).

Record shapes (one JSON object per line):
- hello            {"type":"hello","phase":"init","version":1,
                    "pid":N,"worker":null|"gw0"}
- collected        {"type":"collected","phase":"collection",
                    "count":N,"worker":...}
- collection_error {"type":"collection_error","phase":"collection",
                    "nodeid":<file>,"outcome":"error",
                    "reprcrash":{"path","lineno","message","error_type"}}
- test             {"type":"test","phase":"setup|call|teardown",
                    "nodeid":...,"outcome":"passed|failed|skipped",
                    "duration_ms":N,"xfail":null|"<reason>",
                    "worker":...,"reprcrash":{...}|null}
- sessionfinish    {"type":"sessionfinish","phase":"done",
                    "exitstatus":N,"worker":...}

The output path comes from FASTTEST_PLUGIN_JSONL (set by fasttest
into the run dir); the default is `fasttest-plugin.jsonl` beside
this file. Every hook is best-effort: a reporter failure must never
change the test run itself.
"""

import json
import os


def _path():
    env = os.environ.get("FASTTEST_PLUGIN_JSONL")
    if env:
        return env
    return os.path.join(os.path.dirname(os.path.abspath(__file__)), "fasttest-plugin.jsonl")


def _emit(rec):
    try:
        rec.setdefault("plugin", "fasttest_reporter")
        line = (json.dumps(rec, ensure_ascii=False) + "\n").encode("utf-8", "replace")
        fd = os.open(_path(), os.O_APPEND | os.O_CREAT | os.O_WRONLY, 0o600)
        try:
            os.write(fd, line)
        finally:
            os.close(fd)
    except Exception:
        pass


def _worker():
    return os.environ.get("PYTEST_XDIST_WORKER")


def _error_type(message):
    if not message:
        return None
    first = str(message).splitlines()[0] if str(message).splitlines() else ""
    if first.startswith("assert"):
        return "AssertionError"
    head = first.split(":", 1)[0].strip()
    if (
        head
        and len(head) <= 64
        and " " not in head
        and all(c.isalnum() or c in "_." for c in head)
        and (head.endswith(("Error", "Exception", "Warning")) or head[0].isupper())
    ):
        return head
    return None


def _crash(longrepr):
    if longrepr is None:
        return None
    rc = getattr(longrepr, "reprcrash", None)
    if rc is not None:
        message = str(rc.message)
        return {
            "path": str(rc.path),
            "lineno": rc.lineno if isinstance(rc.lineno, int) else None,
            "message": message,
            "error_type": _error_type(message),
        }
    path = getattr(longrepr, "path", None)
    if path is not None:
        message = str(getattr(longrepr, "message", ""))
        return {
            "path": str(path),
            "lineno": getattr(longrepr, "lineno", None),
            "message": message,
            "error_type": None,
        }
    message = str(longrepr)
    return {"path": "", "lineno": None, "message": message[-2000:], "error_type": _error_type(message)}


_emit(
    {
        "type": "hello",
        "phase": "init",
        "version": 1,
        "pid": os.getpid(),
        "worker": _worker(),
    }
)


def pytest_collection_finish(session):
    _emit(
        {
            "type": "collected",
            "phase": "collection",
            "count": len(session.items),
            "worker": _worker(),
        }
    )


def pytest_collectreport(report):
    if report.failed:
        _emit(
            {
                "type": "collection_error",
                "phase": "collection",
                "nodeid": report.nodeid,
                "outcome": "error",
                "reprcrash": _crash(report.longrepr),
                "worker": _worker(),
            }
        )


def pytest_runtest_logreport(report):
    rec = {
        "type": "test",
        "phase": report.when,
        "nodeid": report.nodeid,
        "outcome": report.outcome,
        "duration_ms": int(round(report.duration * 1000)),
        "xfail": getattr(report, "wasxfail", None),
        "worker": _worker(),
    }
    if report.failed or report.skipped:
        rec["reprcrash"] = _crash(report.longrepr)
    _emit(rec)


def pytest_sessionfinish(session, exitstatus):
    _emit(
        {
            "type": "sessionfinish",
            "phase": "done",
            "exitstatus": int(exitstatus),
            "worker": _worker(),
        }
    )
