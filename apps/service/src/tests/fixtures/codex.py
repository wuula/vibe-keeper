#!/usr/bin/env python3
import base64, hashlib, json, os, struct, sys, time, uuid
metadata_path = os.path.join(os.environ['CODEX_HOME'], 'test-cli-metadata.json')
metadata = json.load(open(metadata_path)) if os.path.exists(metadata_path) else {}
if '--version' in sys.argv:
    open(os.path.join(os.environ['CODEX_HOME'], 'test-version-probed'), 'w').close()
    print(metadata.get('output', 'codex-cli 0.154.0'))
    raise SystemExit(metadata.get('exit', 0))
live = 'proxy' in sys.argv
if live and not metadata.get('live'):
    raise SystemExit(1)
def exact(length):
    data = sys.stdin.buffer.read(length)
    if len(data) != length: raise SystemExit(0)
    return data
def requests():
    if not live:
        for line in sys.stdin.buffer: yield json.loads(line)
        return
    header = b''
    while not header.endswith(b'\r\n\r\n'): header += exact(1)
    key = next(line.split(b':',1)[1].strip() for line in header.split(b'\r\n') if line.lower().startswith(b'sec-websocket-key:'))
    accept = base64.b64encode(hashlib.sha1(key + b'258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest())
    sys.stdout.buffer.write(b'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ' + accept + b'\r\n\r\n'); sys.stdout.buffer.flush()
    while True:
        first, second = exact(2)
        if first & 15 == 8: return
        length = second & 127
        if length == 126: length = struct.unpack('!H', exact(2))[0]
        if length == 127: length = struct.unpack('!Q', exact(8))[0]
        mask = exact(4)
        payload = exact(length)
        yield json.loads(bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload)))
def respond(value):
    payload = json.dumps(value).encode()
    if live:
        prefix = bytes([129, len(payload)]) if len(payload) < 126 else b'\x81\x7e' + struct.pack('!H', len(payload))
        sys.stdout.buffer.write(prefix + payload); sys.stdout.buffer.flush()
    else: print(payload.decode(), flush=True)
for request in requests():
    if 'id' not in request:
        continue
    method = request.get('method')
    if method == 'initialize':
        result = metadata.get('initialize', {'userAgent': 'service-test', 'codexHome': os.environ['CODEX_HOME']})
    elif method == 'thread/loaded/list':
        archived_path = os.path.join(os.environ['CODEX_HOME'], 'test-archives')
        archived = open(archived_path).read().splitlines() if os.path.exists(archived_path) else []
        result = {'data': [name[:-5] for name in os.listdir(os.path.join(os.environ['CODEX_HOME'], 'thread-writer-locks')) if name.endswith('.lock') and name[:-5] not in archived]}
    elif method == 'thread/read':
        turn_path = os.path.join(os.environ['CODEX_HOME'], 'test-turn.json')
        turn = json.load(open(turn_path)) if os.path.exists(turn_path) else {}
        result = {'thread': {'id':request['params']['threadId'], 'source':'cli', 'status':{'type':'active' if turn.get('status') == 'inProgress' else 'idle'}}}
        if metadata.get('empty'):
            result['thread'].update(ephemeral=False, cwd=os.getcwd(), turns=[],
                path=os.path.join(os.environ['CODEX_HOME'], 'sessions', 'rollout-' + request['params']['threadId'] + '.jsonl'))
    elif method == 'thread/archive':
        native = request['params']['threadId']
        mode_path = os.path.join(os.environ['CODEX_HOME'], 'test-close-mode')
        mode = open(mode_path).read() if os.path.exists(mode_path) else ''
        with open(os.path.join(os.environ['CODEX_HOME'], 'test-close-attempts'), 'a') as log: log.write(native + '\n')
        if mode == 'rejected':
            respond({'id':request['id'], 'error':{'code':-32600}})
            continue
        os.makedirs(os.path.join(os.environ['CODEX_HOME'], 'archived_sessions'), exist_ok=True)
        path = os.path.join(os.environ['CODEX_HOME'], 'sessions', 'rollout-' + native + '.jsonl')
        if os.path.exists(path):
            os.rename(path, os.path.join(os.environ['CODEX_HOME'], 'archived_sessions', 'rollout-' + native + '.jsonl'))
        with open(os.path.join(os.environ['CODEX_HOME'], 'test-archives'), 'a') as log: log.write(native + '\n')
        if mode == 'disconnect': raise SystemExit(0)
        result = None if mode == 'malformed' else {}
    elif method == 'thread/resume':
        result = {'thread': {'id': request['params']['threadId']}}
    elif method == 'thread/queue/add':
        result = {'queuedSubmission': {'id': 'queued-service-1', 'clientUserMessageId': request['params']['clientUserMessageId']}}
    elif method in ('turn/start', 'turn/steer'):
        if not live:
            respond({'id': request['id'], 'error': {'code': -32600}})
            continue
        with open(os.path.join(os.environ['CODEX_HOME'], 'test-sends'), 'a') as log: log.write(json.dumps(request['params']) + '\n')
        mode_path = os.path.join(os.environ['CODEX_HOME'], 'test-send-mode')
        mode = open(mode_path).read() if os.path.exists(mode_path) else ''
        if mode == 'disconnect': raise SystemExit(0)
        result = None if mode == 'malformed' else ({'turnId': request['params']['expectedTurnId']} if method == 'turn/steer' else {'turn': {'id': '15a11738-0905-4c9f-8896-9dd9379e744b'}})
    elif method == 'turn/interrupt':
        if not live:
            respond({'id': request['id'], 'error': {'code': -32600}})
            continue
        with open(os.path.join(os.environ['CODEX_HOME'], 'test-interrupts'), 'a') as log: log.write(request['params']['turnId'] + '\n')
        mode_path = os.path.join(os.environ['CODEX_HOME'], 'test-interrupt-mode')
        mode = open(mode_path).read() if os.path.exists(mode_path) else ''
        if mode == 'disconnect': raise SystemExit(0)
        if metadata.get('close'):
            path = os.path.join(os.environ['CODEX_HOME'], 'test-turn.json')
            with open(path, 'w') as out: json.dump({'id':request['params']['turnId'], 'status':'interrupted', 'completedAt':123},out)
        result = None if mode == 'malformed' else {}
    elif method == 'thread/fork':
        result = {'thread': {'id': str(uuid.uuid4())}}
    elif method == 'thread/turns/list':
        delay_path = os.path.join(os.environ['CODEX_HOME'], 'test-turn-delay-ms')
        if os.path.exists(delay_path):
            time.sleep(int(open(delay_path).read()) / 1000)
        turn_path = os.path.join(os.environ['CODEX_HOME'], 'test-turn.json')
        turn = json.load(open(turn_path)) if os.path.exists(turn_path) else {'id': 'turn-1', 'status': 'interrupted', 'completedAt': '2026-09-19T01:00:03Z'}
        result = {'data': [turn]}
    else:
        respond({'id': request['id'], 'error': {'code': -32601}})
        continue
    respond({'id': request['id'], 'result': result})
