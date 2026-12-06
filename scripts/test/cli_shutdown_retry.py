"""Exercise a lost shutdown receipt with an isolated loopback Worker stub."""
import argparse
import json
import os
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import subprocess
import tempfile
from threading import Thread


def verify(cli, stop_before_retry):
    with tempfile.TemporaryDirectory(prefix='framelean-shutdown-') as tmp:
        endpoint = Path(tmp) / 'endpoint.json'
        request_ids = []

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def answer(self, status, value):
                content = json.dumps(value).encode()
                self.send_response(status)
                self.send_header('Content-Type', 'application/json')
                self.send_header('Content-Length', str(len(content)))
                self.end_headers()
                self.wfile.write(content)

            def do_GET(self):
                assert self.path == '/v6/health'
                self.answer(200, {'lifecycle': 'starting'})

            def do_POST(self):
                assert self.path == '/v6/shutdown'
                request_ids.append(json.loads(self.rfile.read(int(self.headers['Content-Length'])))['request_id'])
                if len(request_ids) == 1:
                    if stop_before_retry:
                        endpoint.unlink()
                    self.answer(503, {'error': {'code': 'command_timeout', 'stage': 'gateway',
                                                'message': 'timed out', 'retryable': False}})
                else:
                    endpoint.unlink()
                    self.answer(200, {'request_id': request_ids[-1], 'accepted': True})

        with HTTPServer(('127.0.0.1', 0), Handler) as server:
            endpoint.write_text(json.dumps({'protocol_version': 6, 'token': 'test-only',
                                             'url': f'http://127.0.0.1:{server.server_port}'}))
            thread = Thread(target=server.serve_forever)
            thread.start()
            try:
                result = subprocess.run([cli, '--json', '--request-id', 'shutdown-test', 'worker', 'stop'],
                                        env={**os.environ, 'FRAMELEAN_RUNTIME_DIR': tmp},
                                        capture_output=True, text=True, timeout=15)
                assert result.returncode == 0, result.stdout
                assert request_ids == ['shutdown-test:shutdown'] * (1 if stop_before_retry else 2)
                assert json.loads(result.stdout)['stopped' if stop_before_retry else 'accepted'] is True
            finally:
                server.shutdown()
                thread.join()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--cli', type=Path, required=True)
    cli = parser.parse_args().cli.resolve()
    verify(cli, False)
    verify(cli, True)
    print('PASS shutdown receipt retry uses the original request ID and recognizes an exited Worker')
