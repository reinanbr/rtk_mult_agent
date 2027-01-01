#!/usr/bin/env bash
# Run after cargo build --release. Optional first argument selects a saved build.
set -euo pipefail
export PATH="$(dirname "$(realpath "${1:-target/release/rma}")"):$PATH"
home=$(mktemp -d)
export HOME="$home"
export RMA_HOME="$HOME/rma" XDG_CONFIG_HOME="$HOME/.config" XDG_DATA_HOME="$HOME/.local/share"
trap 'rma daemon stop >/dev/null 2>&1 || true; rm -rf "$home"' EXIT
mkdir -p "$HOME/project/src" "$HOME/bin"
cd "$HOME/project"
git init -q
echo needle > src/file
git add src
git -c user.name=bench -c user.email=bench@example.org commit -qm initial
export REAL_GIT="$(command -v git)"
cat > "$HOME/bin/git" <<'EOF'
#!/bin/sh
echo "$*" >> "$HOME/calls"
exec "$REAL_GIT" "$@"
EOF
chmod +x "$HOME/bin/git"
rma --version
rtk --version
python3 - <<'PY'
import json,os,shlex,shutil,statistics,subprocess,time,pathlib
def run(args,data=None):
    return subprocess.run(args,input=data,stdout=subprocess.PIPE,check=True).stdout
def bench(name,args,data=None):
    run(args,data)
    if shutil.which('hyperfine'):
        cmd=shlex.join(args)
        if data:
            pathlib.Path('../hook').write_bytes(data)
            cmd+=' < ../hook'
        run(['hyperfine','-r','100','--export-json','../result.json',cmd])
        times=[t*1000 for t in json.load(open('../result.json'))['results'][0]['times']]
    else:
        times=[]
        for _ in range(100):
            start=time.perf_counter()
            run(args,data)
            times.append((time.perf_counter()-start)*1000)
    print(f'{name:24} {statistics.median(times):6.2f} {sorted(times)[94]:6.2f}',flush=True)
def execute(args):
    return ['rma','exec','--session','bench','--agent','main','--',*args]
print('case                     median    p95 (ms)')
for exe in ['rtk','rma']:
    bench(exe+' version',[exe,'--version'])
    for command in ['echo hello','git status']:
        data=dict(session_id='bench',tool_name='Bash',tool_input=dict(command=command),
                  hook_event_name='PreToolUse',tool_use_id='test',cwd=os.getcwd())
        bench(exe+' hook '+command,[exe,'hook','claude'],json.dumps(data).encode())
for cmd in ['git status','grep -rn needle src']:
    args=['rtk',*cmd.split()]
    bench('rtk '+cmd,args)
    old=os.environ['PATH']
    os.environ['PATH']=os.environ['HOME']+'/bin:'+old
    for phase in ['cold','repeat']:
        calls=pathlib.Path('../calls')
        calls.write_text('')
        output=run(execute(args))
        print(phase,len(calls.read_text().splitlines()),'git processes,',len(output),'output bytes')
    os.environ['PATH']=old
    bench('rma '+cmd,execute(args))
PY
