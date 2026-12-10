# exterior's hub on a remote device (see hub.rs): the agents run in tmux (own sockets: new ones on "exterior2", older ones on "exterior"), each with its stdin a
# fifo and its stdout and stderr files in ~/.exterior/run/<id>/; this script, on one ssh session, starts and ends them,
# hands them their input and passes their output on as lines of JSON. When the ssh session ends the agents go on
# running; the next hub picks them up where exterior left off (attach, with the offsets it got to).
import errno, fcntl, json, os, queue, select, shutil, signal, subprocess, sys, threading, time

RUN = os.path.expanduser('~/.exterior/run')
PRE = 'exterior-'
TMUX = shutil.which('tmux', path=os.environ.get('PATH', '') + ':/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin')
lock = threading.Lock()


def send(o):
    with lock:
        sys.stdout.write(json.dumps(o) + '\n')
        sys.stdout.flush()


# new agents start on the first socket; sessions on the others (started by an earlier hub, e.g. under another login
# path whose macOS permissions they inherit) are still found, attached and ended, and run on until they finish
SOCKS = ('exterior2', 'exterior')


def tmux(*a, sock=SOCKS[0]):
    return subprocess.run([TMUX, '-L', sock] + list(a), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, universal_newlines=True)


def live():
    out = set()
    for k in SOCKS:
        r = tmux('list-sessions', '-F', '#{session_name}', sock=k)
        if r.returncode == 0:
            out |= set(l[len(PRE):] for l in r.stdout.split() if l.startswith(PRE))
    return out


def end_session(i):
    for k in SOCKS:
        tmux('kill-session', '-t', '=' + PRE + i, sock=k)


def q(s):
    return "'" + s.replace("'", "'\\''") + "'"


W = {}  # id -> what is watched: dir, open files, offsets passed on, partial lines, input queue, when it was seen gone


def writer(d, inq):
    fd, until = None, time.time() + 60
    while fd is None:
        try:
            fd = os.open(d + '/in', os.O_WRONLY | os.O_NONBLOCK)
        except OSError as e:
            if e.errno != errno.ENXIO or time.time() > until or not os.path.isdir(d):
                return
            time.sleep(0.1)
    fcntl.fcntl(fd, fcntl.F_SETFL, fcntl.fcntl(fd, fcntl.F_GETFL) & ~os.O_NONBLOCK)
    while True:
        b = inq.get()
        if b is None:
            break
        try:
            os.write(fd, b)
        except OSError:
            break
    os.close(fd)


def watch(i, off_out, off_err):
    d = os.path.join(RUN, i)
    inq = queue.Queue()
    W[i] = {'d': d, 'f': {'out': None, 'err': None}, 'off': {'out': off_out, 'err': off_err},
            'buf': {'out': b'', 'err': b''}, 'in': inq, 'gone': None}
    threading.Thread(target=writer, args=(d, inq), daemon=True).start()


def start(i, script):
    d = os.path.join(RUN, i)
    end_session(i)
    shutil.rmtree(d, True)
    os.makedirs(d)
    os.mkfifo(d + '/in')
    for n in ('out', 'err'):
        open(d + '/' + n, 'wb').close()
    with open(d + '/run.sh', 'w') as f:
        f.write(script + '\n')
    # stdin opened for reading and writing: the agent never sees it end, whether or not a hub is there to write
    cmd = 'cd %s && /bin/sh ./run.sh 0<>in >out 2>err; echo $? >exit.tmp; mv exit.tmp exit' % q(d)
    r = tmux('new-session', '-d', '-s', PRE + i, '-x', '200', '-y', '50', '/bin/sh', '-c', cmd)
    watch(i, 0, 0)
    if r.returncode != 0:
        with open(d + '/err', 'a') as f:
            f.write('tmux: %s\n' % r.stderr.strip())
        with open(d + '/exit', 'w') as f:
            f.write('127\n')


def descendants(root):
    kids = {}
    for l in subprocess.run(['ps', '-axo', 'pid=,ppid='], stdout=subprocess.PIPE, universal_newlines=True).stdout.splitlines():
        p = l.split()
        if len(p) == 2:
            kids.setdefault(int(p[1]), []).append(int(p[0]))
    out, todo = [], [root]
    while todo:
        p = todo.pop()
        out.append(p)
        todo.extend(kids.get(p, []))
    return out


def kill(i):
    # the agent and what it started (by pid, all under this session's pane), then the session
    out = ''.join(tmux('list-panes', '-t', '=' + PRE + i, '-F', '#{pane_pid}', sock=k).stdout for k in SOCKS)
    pids = []
    for l in out.split():
        if l.isdigit():
            pids += descendants(int(l))
    for p in reversed(pids):
        try:
            os.kill(p, signal.SIGTERM)
        except OSError:
            pass
    end_session(i)

    def later():
        time.sleep(3)
        for p in pids:
            try:
                os.kill(p, signal.SIGKILL)
            except OSError:
                pass
        shutil.rmtree(os.path.join(RUN, i), True)
    threading.Thread(target=later, daemon=True).start()
    drop(i)


def drop(i):
    w = W.pop(i, None)
    if w:
        w['in'].put(None)
        for f in w['f'].values():
            if f:
                f.close()


def pump(i, final):
    w = W[i]
    for n in ('out', 'err'):
        f = w['f'][n]
        if f is None:
            try:
                f = w['f'][n] = open(w['d'] + '/' + n, 'rb')
                f.seek(w['off'][n])
            except OSError:
                continue
        while True:
            b = f.read(1 << 16)
            if not b:
                break
            w['buf'][n] += b
        data = w['buf'][n]
        k = len(data) if final else data.rfind(b'\n') + 1
        if k > 0:
            chunk, w['buf'][n] = data[:k], data[k:]
            w['off'][n] += len(chunk)
            send({'id': i, n: chunk.decode('utf-8', 'replace'), 'off': w['off'][n]})


def finish(i, code):
    pump(i, True)
    send({'id': i, 'exit': code})
    d = W[i]['d']
    drop(i)
    shutil.rmtree(d, True)


def handle(m):
    op, i = m.get('op'), m.get('id', '')
    if i and ('/' in i or i.startswith('.')):
        return
    if op == 'start':
        start(i, m['script'])
    elif op == 'in' and i in W:
        W[i]['in'].put(m['data'].encode('utf-8'))
    elif op == 'kill':
        kill(i)
    elif op == 'attach':
        if os.path.isdir(os.path.join(RUN, i)):
            watch(i, m.get('out', 0), m.get('err', 0))
        else:
            send({'id': i, 'exit': -1})
    elif op == 'reap':
        keep = set(m.get('keep', []))
        for x in live() - keep:
            kill(x)
        for x in os.listdir(RUN):
            if x not in keep:
                shutil.rmtree(os.path.join(RUN, x), True)


def main():
    if not TMUX:
        send({'hub': 'error', 'why': 'no tmux'})
        sys.exit(3)
    os.makedirs(RUN, exist_ok=True)
    send({'hub': 'ready', 'v': 1})
    buf, seen, alive = b'', 0.0, set()
    while True:
        r, _, _ = select.select([0], [], [], 0.05)
        if r:
            b = os.read(0, 1 << 16)
            if not b:
                break
            buf += b
            while b'\n' in buf:
                line, buf = buf.split(b'\n', 1)
                if line.strip():
                    try:
                        handle(json.loads(line.decode('utf-8')))
                    except Exception as e:
                        sys.stderr.write('hub: %r\n' % e)
        now = time.time()
        if now - seen > 1:
            alive, seen = live(), now
        for i in list(W):
            w = W[i]
            pump(i, False)
            ex = w['d'] + '/exit'
            if os.path.exists(ex):
                try:
                    code = int(open(ex).read().strip() or '-1')
                except (OSError, ValueError):
                    code = -1
                finish(i, code)
            elif i not in alive and seen >= now:
                # gone without an exit code (killed, the device restarted): once more after a second, then over
                if w['gone'] is None:
                    w['gone'] = now
                elif now - w['gone'] > 1:
                    finish(i, -1)
            else:
                w['gone'] = None


if __name__ == '__main__':
    main()
