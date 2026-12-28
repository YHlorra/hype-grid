"""Serve one local workbench page, then let the iframe talk directly to HYPE Grid."""
import argparse
from http.server import BaseHTTPRequestHandler, HTTPServer


def serve_once(port):
    origin = f'http://127.0.0.1:{port}'
    page = f'''<!doctype html>
<html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>HYPE Grid | Simulation</title>
<link rel="icon" href="data:,">
<style>body {{margin:0}} iframe {{display:block;width:100%;height:100vh;border:0}}</style>
<iframe title="HYPE Grid simulation" src="{origin}/embed" referrerpolicy="no-referrer"></iframe>
</html>'''.encode()

    class Workbench(BaseHTTPRequestHandler):
        timeout = 5

        def do_GET(self):
            if self.headers.get('Host') != host or self.path != '/':
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header('Content-Type', 'text/html; charset=utf-8')
            self.send_header('Content-Length', str(len(page)))
            self.send_header('Cache-Control', 'no-store')
            self.send_header('Content-Security-Policy', f"default-src 'none'; frame-src {origin}; "
                             "style-src 'unsafe-inline'; img-src data:; frame-ancestors 'none'")
            self.end_headers()
            self.wfile.write(page)

    with HTTPServer(('127.0.0.1', 0), Workbench) as server:
        host = f'127.0.0.1:{server.server_port}'
        server.timeout = 60
        print(f'Open http://{host}/ within 60 seconds (one request)', flush=True)
        server.handle_request()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('port', type=int, help='HYPE Grid HTTP port on 127.0.0.1')
    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        parser.error('port must be in 1..65535')
    serve_once(args.port)
