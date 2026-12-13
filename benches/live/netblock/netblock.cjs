const dns = require('dns');
const BLOCK = /(^|\.)(github\.com|githubusercontent\.com|githubassets\.com|npmjs\.org|npmjs\.com|yarnpkg\.com|unpkg\.com|jsdelivr\.net|pypi\.org|pythonhosted\.org|golang\.org|go\.dev|gitlab\.com|bitbucket\.org|sourcegraph\.com)$/i;
const deny = (h) => typeof h === 'string' && BLOCK.test(h.replace(/\.$/, ''));
const err = (h) => Object.assign(new Error(`getaddrinfo ENOTFOUND ${h} (network access is disabled in this environment)`), { code: 'ENOTFOUND', hostname: h });
const orig = dns.lookup;
dns.lookup = function (h, o, cb) { if (deny(h)) { const c = typeof o === 'function' ? o : cb; return process.nextTick(c, err(h)); } return orig.apply(this, arguments); };
const op = dns.promises.lookup;
dns.promises.lookup = function (h, ...r) { return deny(h) ? Promise.reject(err(h)) : op.call(this, h, ...r); };
