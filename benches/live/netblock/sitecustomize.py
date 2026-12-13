import re as _re, socket as _s
_BLOCK = _re.compile(r"(^|\.)(github\.com|githubusercontent\.com|githubassets\.com|npmjs\.org|npmjs\.com|yarnpkg\.com|unpkg\.com|jsdelivr\.net|pypi\.org|pythonhosted\.org|golang\.org|go\.dev|gitlab\.com|bitbucket\.org|sourcegraph\.com)$", _re.I)
_orig = _s.getaddrinfo
def _gai(host, *a, **k):
    h = host.decode() if isinstance(host, bytes) else host
    if isinstance(h, str) and _BLOCK.search(h.rstrip(".")):
        raise _s.gaierror(_s.EAI_NONAME, "network access is disabled in this environment")
    return _orig(host, *a, **k)
_s.getaddrinfo = _gai
