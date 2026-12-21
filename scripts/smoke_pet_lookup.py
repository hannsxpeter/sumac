"""Exercise an OpenAPI path parameter against a known pet on loopback."""

import json
import subprocess
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from threading import Thread


class PetStore(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/openapi.json":
            value = {
                "openapi": "3.0.0",
                "info": {"title": "Local Pets", "version": "1"},
                "servers": [{"url": f"http://127.0.0.1:{self.server.server_port}"}],
                "paths": {
                    "/pet/{petId}": {
                        "get": {
                            "operationId": "getPetById",
                            "parameters": [{
                                "name": "petId", "in": "path", "required": True,
                                "schema": {"type": "integer"},
                            }],
                            "responses": {"200": {"description": "Pet found"}},
                        }
                    }
                },
            }
        elif self.path == "/pet/1":
            value = {"id": 1, "name": "Mochi"}
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(value).encode())


def main(binary):
    with HTTPServer(("127.0.0.1", 0), PetStore) as server:
        url = f"http://127.0.0.1:{server.server_port}/openapi.json"
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            result = subprocess.check_output(
                [binary, "api", url, "getPetById", "petId=1", "--pretty"], timeout=20
            )
        finally:
            server.shutdown()
            thread.join(timeout=2)
        if json.loads(result) != {"id": 1, "name": "Mochi"}:
            raise SystemExit(f"Unexpected pet response: {result!r}")


if __name__ == "__main__":
    main(sys.argv[1])
