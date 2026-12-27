#!/usr/bin/env python3
"""Bridge between neural-sgdb's HTTP embedder contract and a local Ollama.

`NEURAL_SGDB_EMBEDDER=http` in `examples/mcp_server.rs` posts

    POST /embed        {"text": "..."}      -> {"embedding": [float, ...]}

Ollama serves embeddings on a different route/shape:

    POST /api/embed    {"model": "...", "input": "..."}
        -> {"embeddings": [[float, ...]], ...}

This stdlib-only bridge (http.server + urllib) translates one into the other,
so an Ollama embedding model (default `qwen3-embedding:0.6b`, 1024-dim) can
back neural-sgdb without adding any dependency to the Rust crates. Vectors are
L2-normalized before leaving the bridge.

Run:
    python scripts/ollama_embed_server.py [--port 8792]
        [--model qwen3-embedding:0.6b] [--ollama-url http://127.0.0.1:11434]

Environment fallbacks: OLLAMA_HOST, NEURAL_SGDB_OLLAMA_EMBED_MODEL,
NEURAL_SGDB_OLLAMA_EMBED_PORT.

Routes:
    POST /embed   {"text": "..."} -> {"embedding": [...]}
    GET  /health  -> {"ok": true, "model": ...} (503 if Ollama/model missing)
"""

import argparse
import json
import math
import os
import sys
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

DEFAULT_MODEL = "qwen3-embedding:0.6b"
DEFAULT_PORT = 8792
DEFAULT_OLLAMA_URL = "http://127.0.0.1:11434"
MAX_REQUEST_BYTES = 1024 * 1024
EMBED_TIMEOUT_S = 120.0


def _env_int(name: str, default: int) -> int:
    try:
        return int(os.environ.get(name, "") or default)
    except ValueError:
        return default


def normalize_ollama_url(raw: str) -> str:
    url = (raw or "").strip().rstrip("/")
    if not url:
        return DEFAULT_OLLAMA_URL
    if "://" not in url:
        url = "http://" + url
    return url


def l2_normalize(vec):
    norm = math.sqrt(sum(x * x for x in vec))
    if norm > 0.0 and math.isfinite(norm):
        return [x / norm for x in vec]
    return vec


def _as_vector(raw):
    if not isinstance(raw, list) or not raw:
        raise ValueError("Ollama nao devolveu embedding nao-vazio")
    out = []
    for x in raw:
        if isinstance(x, bool) or not isinstance(x, (int, float)):
            raise ValueError("embedding com valor nao numerico")
        f = float(x)
        if not math.isfinite(f):
            raise ValueError("embedding nao-finito")
        out.append(f)
    return out


def ollama_embed(ollama_url, model, text, timeout=EMBED_TIMEOUT_S):
    req = urllib.request.Request(
        ollama_url + "/api/embed",
        data=json.dumps({"model": model, "input": text}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    embs = data.get("embeddings")
    if isinstance(embs, list) and embs:
        vec = _as_vector(embs[0])
    else:
        # Ollama antigo devolvia {"embedding": [...]} (sem o plural)
        vec = _as_vector(data.get("embedding"))
    return l2_normalize(vec)


def ollama_tags(ollama_url, timeout=5.0):
    with urllib.request.urlopen(ollama_url + "/api/tags", timeout=timeout) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    return [m.get("name", "") for m in data.get("models", []) if isinstance(m, dict)]


def model_present(model, names):
    return any(n == model or (":" not in model and n.split(":")[0] == model) for n in names)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "nsgdb-ollama-embed/1.0"

    def log_message(self, fmt, *args):
        if os.environ.get("NEURAL_SGDB_OLLAMA_EMBED_VERBOSE"):
            sys.stderr.write("[ollama-embed] " + (fmt % args) + "\n")

    def _send(self, code, obj):
        body = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.split("?", 1)[0] != "/health":
            return self._send(
                404, {"error": "rota desconhecida: use GET /health ou POST /embed"}
            )
        cfg = self.server.cfg
        try:
            names = ollama_tags(cfg["ollama_url"])
        except Exception as e:  # noqa: BLE001
            return self._send(
                503,
                {
                    "ok": False,
                    "model": cfg["model"],
                    "error": f"Ollama inacessivel em {cfg['ollama_url']}: {e}",
                },
            )
        if not model_present(cfg["model"], names):
            return self._send(
                503,
                {
                    "ok": False,
                    "model": cfg["model"],
                    "error": f"modelo ausente no Ollama (rode: ollama pull {cfg['model']})",
                },
            )
        return self._send(
            200, {"ok": True, "model": cfg["model"], "ollama_url": cfg["ollama_url"]}
        )

    def do_POST(self):
        if self.path.split("?", 1)[0] != "/embed":
            return self._send(404, {"error": "rota desconhecida: use POST /embed"})
        try:
            n = int(self.headers.get("Content-Length", 0))
        except ValueError:
            return self._send(400, {"error": "Content-Length invalido"})
        if n <= 0 or n > MAX_REQUEST_BYTES:
            return self._send(400, {"error": "corpo vazio ou maior que 1 MiB"})
        try:
            req = json.loads(self.rfile.read(n).decode("utf-8"))
        except Exception as e:  # noqa: BLE001
            return self._send(400, {"error": f"JSON invalido: {e}"})
        text = req.get("text") if isinstance(req, dict) else None
        if not isinstance(text, str) or not text:
            return self._send(400, {"error": "campo 'text' (string nao-vazia) obrigatorio"})
        cfg = self.server.cfg
        try:
            vec = ollama_embed(cfg["ollama_url"], cfg["model"], text, cfg["timeout"])
        except urllib.error.HTTPError as e:
            detail = ""
            try:
                detail = e.read().decode("utf-8", "replace")[:400]
            except Exception:  # noqa: BLE001
                pass
            return self._send(502, {"error": f"Ollama HTTP {e.code}: {detail}"})
        except Exception as e:  # noqa: BLE001
            return self._send(502, {"error": f"falha chamando Ollama: {e}"})
        return self._send(200, {"embedding": vec})


class Server(ThreadingHTTPServer):
    daemon_threads = True
    # No Windows SO_REUSEADDR permite dois binds na mesma porta (dois bridges);
    # no POSIX e' o que evita TIME_WAIT atrapalhar o restart.
    allow_reuse_address = os.name != "nt"


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument(
        "--port",
        type=int,
        default=_env_int("NEURAL_SGDB_OLLAMA_EMBED_PORT", DEFAULT_PORT),
    )
    ap.add_argument(
        "--model", default=os.environ.get("NEURAL_SGDB_OLLAMA_EMBED_MODEL", DEFAULT_MODEL)
    )
    ap.add_argument(
        "--ollama-url", default=os.environ.get("OLLAMA_HOST", DEFAULT_OLLAMA_URL)
    )
    ap.add_argument("--timeout", type=float, default=EMBED_TIMEOUT_S)
    args = ap.parse_args(argv)
    ollama_url = normalize_ollama_url(args.ollama_url)
    srv = Server((args.host, args.port), Handler)
    srv.cfg = {"ollama_url": ollama_url, "model": args.model, "timeout": args.timeout}
    print(
        f"ollama_embed_server: http://{args.host}:{args.port} -> {ollama_url} "
        f"(model={args.model})",
        flush=True,
    )
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        srv.server_close()


if __name__ == "__main__":
    main()
