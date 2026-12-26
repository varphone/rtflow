import socket, hashlib, re, sys
def exchange(req_lines):
    s = socket.create_connection(('127.0.0.1', 8554), timeout=5)
    s.sendall(('\r\n'.join(req_lines) + '\r\n\r\n').encode())
    data = b''
    s.settimeout(3)
    try:
        while b'\r\n\r\n' not in data:
            chunk = s.recv(65536)
            if not chunk: break
            data += chunk
    except socket.timeout: pass
    s.close()
    return data.decode(errors='replace')
uri = 'rtsp://127.0.0.1:8554/live/bench'
resp = exchange([f'DESCRIBE {uri} RTSP/1.0', 'CSeq: 1', 'Accept: application/sdp'])
print('CHALLENGE:', resp.split('\r\n')[0])
m = re.search(r'Digest ([^\r\n]+)', resp)
print('WWW-Authenticate:', m.group(0) if m else 'NONE')
if not m: sys.exit(0)
params = dict(re.findall(r'(\w+)="([^"]*)"', m.group(1)))
realm, nonce, qop = params.get('realm',''), params.get('nonce',''), params.get('qop','auth')
user, pw = 'alice', 'secret'
ha1 = hashlib.md5(f'{user}:{realm}:{pw}'.encode()).hexdigest()
ha2 = hashlib.md5(f'DESCRIBE:{uri}'.encode()).hexdigest()
nc, cnonce = '00000001', '0a4f113b'
if qop == 'auth':
    response = hashlib.md5(f'{ha1}:{nonce}:{nc}:{cnonce}:{qop}:{ha2}'.encode()).hexdigest()
    auth = f'Digest username="{user}", realm="{realm}", nonce="{nonce}", uri="{uri}", response="{response}", nc={nc}, cnonce="{cnonce}", qop={qop}'
else:
    response = hashlib.md5(f'{ha1}:{nonce}:{ha2}'.encode()).hexdigest()
    auth = f'Digest username="{user}", realm="{realm}", nonce="{nonce}", uri="{uri}", response="{response}"'
resp2 = exchange([f'DESCRIBE {uri} RTSP/1.0', 'CSeq: 2', 'Accept: application/sdp', f'Authorization: {auth}'])
print('AUTHENTICATED:', resp2.split('\r\n')[0])
resp3 = exchange([f'DESCRIBE {uri} RTSP/1.0', 'CSeq: 3', f'Authorization: {auth.replace(response, "0"*32)}'])
print('WRONG-PASSWORD:', resp3.split('\r\n')[0])
