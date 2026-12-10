# Wrapper-overhead A/B (docs/verification/bench.md, 2026-12-10 entry).
# Setup: copy benches/selection/fixtures/cargo-ws to /tmp/ftb/cw and
# vitest-app to /tmp/ftb/va, `git init` + commit each, `npm install` in va.
# Put the binaries to compare at /tmp/ftb/ft-<name> and list <name> in R.
import subprocess,time,statistics
cw="/tmp/ftb/cw";va="/tmp/ftb/va"
cases=[("cargo",cw,["cargo","test","--workspace"],"cargo"),("vitest",va,[va+"/node_modules/.bin/vitest","run"],"vitest")]
def once(cmd,cwd):
    s=time.perf_counter();subprocess.run(cmd,cwd=cwd,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL);return time.perf_counter()-s
for name,d,bare,rn in cases:
    R={"bare":[],"old":[],"new":[],"rel":[],"rel2":[]}
    for i in range(16):
        for k in R:
            cmd=bare if k=="bare" else [f"/tmp/ftb/ft-{k}","run","--state-dir",f"/tmp/ftb/st-{k}-{name}","--runner",rn,"--json"]
            t=once(cmd,d)
            if i>=1: R[k].append(t)
    m={k:statistics.median(v)*1000 for k,v in R.items()}
    print(name, "  ".join(f"{k} {v:.1f}ms (+{v-m['bare']:.1f})" for k,v in m.items()), "N=15 interleaved")
