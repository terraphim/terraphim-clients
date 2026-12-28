"""A small cargo registry on 127.0.0.1 with the protocol of crates.io.

It serves the sparse index, accepts `cargo publish` and serves downloads, so the
release script and the real cargo run against it without crates.io.
"""
import hashlib
import json
import struct
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class LocalRegistry:
    def __init__(self):
        self.entries = {}  # name -> version -> index entry
        self.crates = {}  # (name, version) -> bytes
        self.uploads = []  # names in the order of the uploads
        self.refuse_after = None  # refuse uploads after this number of them
        registry = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def answer(self, status, body=b""):
                self.send_response(status)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                parts = self.path.strip("/").split("/")
                if self.path == "/index/config.json":
                    body = {"dl": f"{registry.url}/dl", "api": registry.url}
                    return self.answer(200, json.dumps(body).encode())
                if parts[0] == "index" and parts[-1] in registry.entries:
                    lines = [json.dumps(entry) for entry in registry.entries[parts[-1]].values()]
                    return self.answer(200, "\n".join(lines).encode())
                if parts[0] == "dl" and tuple(parts[1:3]) in registry.crates:
                    return self.answer(200, registry.crates[tuple(parts[1:3])])
                return self.answer(404)

            def do_PUT(self):
                body = self.rfile.read(int(self.headers["Content-Length"]))
                if self.path != "/api/v1/crates/new" or self.headers["Authorization"] != "local-token":
                    return self.answer(403)
                if registry.refuse_after is not None and len(registry.uploads) >= registry.refuse_after:
                    return self.answer(503)
                size = struct.unpack("<I", body[:4])[0]
                metadata, rest = json.loads(body[4 : 4 + size]), body[4 + size :]
                registry.add(metadata, rest[4 : 4 + struct.unpack("<I", rest[:4])[0]])
                registry.uploads.append(metadata["name"])
                return self.answer(200, b'{"warnings":{"invalid_categories":[],"invalid_badges":[],"other":[]}}')

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def add(self, metadata, crate):
        dependencies = [
            {
                "name": d.get("explicit_name_in_toml") or d["name"],
                "package": d["name"] if d.get("explicit_name_in_toml") else None,
                "req": d["version_req"],
                **{key: d.get(key) for key in ("features", "optional", "default_features", "target", "kind", "registry")},
            }
            for d in metadata["deps"]
        ]
        name, version = metadata["name"], metadata["vers"]
        self.crates[name, version] = crate
        self.entries.setdefault(name, {})[version] = {
            "name": name,
            "vers": version,
            "deps": dependencies,
            "cksum": hashlib.sha256(crate).hexdigest(),
            "features": metadata["features"],
            "yanked": False,
        }

    def close(self):
        self.server.shutdown()
        self.server.server_close()
