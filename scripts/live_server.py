#!/usr/bin/env python3
"""Sirve segmentos DASH a ritmo de directo (cada segmento se libera cuando le toca).
Uso: live_server.py <directorio> [puerto]. Solo para pruebas."""
import http.server, os, re, sys, threading, time
os.chdir(sys.argv[1]); t0 = [None]; lock = threading.Lock()
class H(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        m = re.search(r'^/([va])-(\d+)\.m4s', self.path)
        if m:
            with lock:
                if t0[0] is None: t0[0] = time.time()
            ts = 12800 if m.group(1) == 'v' else 44100
            wait = int(m.group(2)) / ts - (time.time() - t0[0])
            if wait > 0: time.sleep(wait)
        super().do_GET()
http.server.ThreadingHTTPServer(('127.0.0.1', int(sys.argv[2]) if len(sys.argv) > 2 else 8803), H).serve_forever()
