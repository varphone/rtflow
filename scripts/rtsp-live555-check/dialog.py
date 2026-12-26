#!/usr/bin/env python3
"""Raw RTSP dialogue probes comparing an RTSP server against reference behavior.

Each probe prints one JSON line. Servers are started externally; this script
only speaks RTSP/1.0 over TCP (plus raw interleaved-frame skipping).
Usage: rtsp_dialog.py <label> <host> <port> <aggregate-path>
"""
import socket, sys, json

class Conn:
    def __init__(self, host, port):
        self.sock = socket.create_connection((host, port), timeout=5)
        self.buf = b''
        self.cseq = 0
        self.skipped = 0
    def close(self):
        try: self.sock.close()
        except OSError: pass
    def _fill(self):
        data = self.sock.recv(65536)
        if not data: raise EOFError('connection closed')
        self.buf += data
    def read_response(self):
        self.sock.settimeout(5)
        while True:
            # Skip complete interleaved `$` frames (media may precede the
            # response, as live555 does after PLAY).
            while self.buf[:1] == b'$' and len(self.buf) >= 4:
                flen = int.from_bytes(self.buf[2:4], 'big') + 4
                if len(self.buf) < flen: break
                self.buf = self.buf[flen:]
                self.skipped += 1
            if self.buf[:1] == b'$':
                self._fill(); continue
            end = self.buf.find(b'\r\n\r\n')
            if end < 0:
                if len(self.buf) > 65536: raise ValueError('header too large')
                self._fill(); continue
            head = self.buf[:end].decode(errors='replace')
            lines = head.split('\r\n')
            headers = {}
            for line in lines[1:]:
                if ':' in line:
                    k, v = line.split(':', 1)
                    headers[k.strip().lower()] = v.strip()
            clen = int(headers.get('content-length', '0') or 0)
            if len(self.buf) < end + 4 + clen:
                self._fill(); continue
            body = self.buf[end+4:end+4+clen]
            self.buf = self.buf[end+4+clen:]
            parts = lines[0].split(' ', 2)
            status = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 0
            return status, lines[0], headers, body
    def request(self, method, url, extra=None, body=b'', version='RTSP/1.0', cseq=None, content_type=None):
        if cseq is None:
            self.cseq += 1; cseq = self.cseq
        lines = [f'{method} {url} {version}', f'CSeq: {cseq}']
        if extra: lines += extra
        if content_type: lines.append(f'Content-Type: {content_type}')
        if body or content_type: lines.append(f'Content-Length: {len(body)}')
        self.sock.sendall(('\r\n'.join(lines) + '\r\n\r\n').encode() + body)
        skipped0 = self.skipped
        status, first, headers, rbody = self.read_response()
        return status, first, headers, rbody, self.skipped - skipped0

def emit(label, probe, status=None, note='', **kw):
    rec = {'target': label, 'probe': probe, 'status': status, 'note': note}
    rec.update(kw)
    print(json.dumps(rec), flush=True)

def track_urls(base, sdp, headers):
    cbase = headers.get('content-base') or headers.get('content-location') or base
    session_control = None
    urls = []
    in_media = False
    for line in sdp.split('\r\n'):
        if line.startswith('m='): in_media = True
        elif line.startswith('a=control:'):
            ctl = line[len('a=control:'):].strip()
            if not in_media:
                session_control = ctl
            elif ctl in ('*', ''):
                urls.append(cbase)
            elif '://' in ctl:
                urls.append(ctl)
            elif ctl.startswith('/'):
                origin = cbase.split('/', 3)
                urls.append('/'.join(origin[:3]) + ctl)
            else:
                prefix = session_control if session_control and session_control != '*' else ''
                mid = (prefix + '/') if prefix else ''
                urls.append(cbase.rstrip('/') + '/' + mid + ctl)
    return urls

def describe_no_cseq(c, base):
    c.sock.sendall(f'DESCRIBE {base} RTSP/1.0\r\nAccept: application/sdp\r\n\r\n'.encode())
    sk0 = c.skipped
    status, first, headers, body = c.read_response()
    return status, first, headers, body, c.skipped - sk0

def suite(label, host, port, path):
    urlhost = f'[{host}]' if ':' in host and not host.startswith('[') else host
    base = f'rtsp://{urlhost}:{port}{path}'
    # ---- stateless probes (fresh connection each) ----
    def one(fn):
        c = Conn(host, port)
        try: return fn(c)
        finally: c.close()
    def rec(label2, probe, fn):
        try:
            status, first, headers, body, skipped = fn()
            keep = {k: headers[k] for k in ('public','session','transport','range','www-authenticate','content-base','server') if k in headers}
            emit(label2, probe, status, first, headers=keep, skipped=skipped, body_len=len(body))
            return status, headers, body
        except Exception as e:
            emit(label2, probe, None, f'{type(e).__name__}: {e}')
            return None, {}, b''
    rec(label, 'options_star', lambda: one(lambda c: c.request('OPTIONS', '*')))
    rec(label, 'options_url', lambda: one(lambda c: c.request('OPTIONS', base)))
    rec(label, 'options_rtsp2', lambda: one(lambda c: c.request('OPTIONS', base, version='RTSP/2.0')))
    st, hd, sdp_body = rec(label, 'describe_agg', lambda: one(lambda c: c.request('DESCRIBE', base, ['Accept: application/sdp'])))
    sdp = sdp_body.decode(errors='replace')
    tracks = track_urls(base, sdp, hd) if st == 200 else []
    track0 = tracks[0] if tracks else base + '/track1'
    emit(label, 'sdp_summary', st, ' '.join(l for l in sdp.split('\r\n') if l.startswith(('m=','a=control','a=range','a=type','a=rtpmap','a=fmtp','a=framerate')))[:600])
    rec(label, 'describe_track', lambda: one(lambda c: c.request('DESCRIBE', track0, ['Accept: application/sdp'])))
    rec(label, 'describe_missing', lambda: one(lambda c: c.request('DESCRIBE', base + '-missing', ['Accept: application/sdp'])))
    rec(label, 'describe_bad_accept', lambda: one(lambda c: c.request('DESCRIBE', base, ['Accept: application/foo'])))
    rec(label, 'describe_rtsp2', lambda: one(lambda c: c.request('DESCRIBE', base, ['Accept: application/sdp'], version='RTSP/2.0')))
    rec(label, 'describe_no_cseq', lambda: one(lambda c: describe_no_cseq(c, base)))
    rec(label, 'unknown_method', lambda: one(lambda c: c.request('FROBNICATE', base)))
    rec(label, 'play_without_setup', lambda: one(lambda c: c.request('PLAY', base, ['Session: deadbeef'])))
    rec(label, 'setup_bad_transport_port', lambda: one(lambda c: c.request('SETUP', track0, ['Transport: RTP/AVP;unicast;client_port=abc-def'])))
    rec(label, 'setup_unknown_track', lambda: one(lambda c: c.request('SETUP', base + '/nosuchtrack', ['Transport: RTP/AVP;unicast;client_port=41000-41001'])))
    rec(label, 'setup_missing_transport', lambda: one(lambda c: c.request('SETUP', track0)))
    # ---- session flow over UDP ----
    c = None
    try:
        c = Conn(host, port)
        st, _, hd, _, _ = c.request('OPTIONS', base)
        st, _, hd, _, _ = c.request('DESCRIBE', base, ['Accept: application/sdp'])
        session = None
        for i, turl in enumerate(tracks):
            portpair = 41000 + i*2
            st, first, hd, _, _ = c.request('SETUP', turl, [f'Transport: RTP/AVP;unicast;client_port={portpair}-{portpair+1}'])
            emit(label, f'setup_track{i}', st, first, headers={k: hd[k] for k in ('session','transport') if k in hd})
            if 'session' in hd: session = hd['session'].split(';')[0].strip()
        if session:
            st, first, hd, _, sk = c.request('PLAY', base, [f'Session: {session}'])
            emit(label, 'play_agg', st, first, headers={k: hd[k] for k in ('range','session') if k in hd}, skipped=sk)
            st, first, hd, _, _ = c.request('GET_PARAMETER', base, [f'Session: {session}'])
            emit(label, 'get_parameter_session', st, first)
            st, first, hd, body, _ = c.request('GET_PARAMETER', base)
            emit(label, 'get_parameter_nosession', st, first, body=body[:60].decode(errors='replace'))
            st, first, hd, _, _ = c.request('SET_PARAMETER', base, [f'Session: {session}'], body=b'x-test: 1\r\n', content_type='text/parameters')
            emit(label, 'set_parameter', st, first)
            st, first, hd, _, _ = c.request('PAUSE', base, [f'Session: {session}'])
            emit(label, 'pause', st, first)
            for name, rng in [('play_now','npt=now-'), ('play_bounded','npt=0.000-3.000'), ('play_seek5','npt=5-'), ('play_clock_past','clock=20200101T000000Z-')]:
                st, first, hd, _, _ = c.request('PLAY', base, [f'Session: {session}', f'Range: {rng}'])
                emit(label, name, st, first, headers={k: hd[k] for k in ('range',) if k in hd})
            st, first, hd, _, _ = c.request('TEARDOWN', base, [f'Session: {session}'])
            emit(label, 'teardown', st, first)
    except Exception as e:
        emit(label, 'session_flow_error', None, f'{type(e).__name__}: {e}')
    finally:
        if c is not None:
            c.close()
    # ---- TCP interleaved flow (single track) ----
    rec(label, 'setup_tcp_interleaved_flow', lambda: tcp_flow(label, host, port, base, tracks))

def tcp_flow(label, host, port, base, tracks):
    c = Conn(host, port)
    try:
        c.request('OPTIONS', base)
        c.request('DESCRIBE', base, ['Accept: application/sdp'])
        if not tracks: raise ValueError('no tracks')
        st, first, hd, _, _ = c.request('SETUP', tracks[0], ['Transport: RTP/AVP/TCP;unicast;interleaved=0-1'])
        session = hd.get('session','').split(';')[0].strip()
        emit(label, 'setup_tcp', st, first, headers={k: hd[k] for k in ('session','transport') if k in hd})
        st, first, hd, _, sk = c.request('PLAY', base, [f'Session: {session}'] if session else [])
        emit(label, 'play_tcp', st, first, skipped=sk)
        st, first, hd, _, sk = c.request('TEARDOWN', base, [f'Session: {session}'] if session else [])
        emit(label, 'teardown_tcp', st, first, skipped=sk)
        return st, first, hd, b'', sk
    finally:
        c.close()

if __name__ == '__main__':
    label, host, port, path = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
    suite(label, host, port, path)
