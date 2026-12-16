"""Guest-only local answer provider. No account, real customer data or network egress."""

import contextlib
import http.server
import json
import os
import shutil
import subprocess
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path


class LocalFixture(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_args):
        # Do not record headers, prompts, transcripts or answers.
        pass

    def authorized(self):
        if self.headers.get("Authorization") != self.server.expected:
            self.server.rejections += 1
            self.send_error(401)
            return False
        return True

    def do_GET(self):
        if not self.authorized():
            return
        if self.path != "/v1/models":
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"data":[{"id":"freely-loopback"}]}')

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        if self.path != "/v1/chat/completions" or not 0 < length < 1_000_000:
            self.send_error(400)
            return
        body = json.loads(self.rfile.read(length))
        if not self.authorized():
            return
        if body.get("model") != "freely-loopback" or not body.get("stream"):
            self.send_error(400)
            return
        self.server.calls += 1
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(b'data: {"model":"freely-loopback","choices":[{"index":0,"delta":{"content":"Fixture reply."}}]}\n\n')
        if self.server.calls == 2:
            # Keep the meeting request in flight until the driver has proved
            # that Hide completed. The first call is the approved setup test.
            self.wfile.flush()
            self.server.first_delta.set()
            if not self.server.finish_answer.wait(timeout=20):
                return
        self.wfile.write(b'data: {"model":"freely-loopback","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}\n\n'
                         b'data: [DONE]\n\n')


@contextlib.contextmanager
def local_provider(kind, share):
    if kind in ("fixture", "custom-key", "custom-no-key"):
        with http.server.ThreadingHTTPServer(("127.0.0.1", 1234), LocalFixture) as server:
            server.calls = 0
            server.rejections = 0
            server.first_delta = threading.Event()
            server.finish_answer = threading.Event()
            server.expected = "Bearer freely-guest-fixture" if kind == "custom-key" else None
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                yield server
                if server.calls != 2:
                    raise RuntimeError("Expected exactly one sample and one meeting answer")
            finally:
                server.finish_answer.set()
                server.shutdown()
                thread.join(timeout=5)
        return
    if kind == "lm-studio":
        with lm_studio(share) as daemon:
            yield daemon
        return
    root = Path.home() / "freely-test-server"
    shutil.copytree(share / "provider", root)
    shutil.copyfile(share / "answer.gguf", root / "answer.gguf")
    env = dict(os.environ, OLLAMA_NO_CLOUD="1", OLLAMA_CONTEXT_LENGTH="4096",
               OLLAMA_MODELS=str(root / "models"), OLLAMA_HOST="127.0.0.1:11434",
               OLLAMA_NUM_PARALLEL="1", OLLAMA_MAX_LOADED_MODELS="1", OLLAMA_LLM_LIBRARY="cpu")
    if kind == "ollama":
        args = ["./ollama", "serve"]
        url = "http://127.0.0.1:11434/api/tags"
    elif kind == "llama-server":
        args = ["./llama-server", "--offline", "-m", "answer.gguf", "--alias", "Freely-QA",
                "--host", "127.0.0.1", "--port", "9931", "-ngl", "0", "-c", "4096", "-t", "3", "--no-ui"]
        url = "http://127.0.0.1:9931/health"
    else:
        raise ValueError("Unsupported local provider")
    with (root / "server.log").open("wb") as log, subprocess.Popen(
        args, cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
    ) as process:
        try:
            deadline = time.monotonic() + 90
            while process.poll() is None and time.monotonic() < deadline:
                try:
                    with urllib.request.urlopen(url, timeout=2) as response:
                        if response.status == 200:
                            break
                except (OSError, urllib.error.URLError):
                    time.sleep(.2)
            else:
                raise RuntimeError(f"Local server was not ready, exit code {process.poll()}")
            if kind == "ollama":
                (root / "Modelfile").write_text("FROM ./answer.gguf\nPARAMETER num_gpu 0\nPARAMETER num_ctx 4096\n")
                subprocess.run(["./ollama", "create", "freely-qa", "-f", "Modelfile"],
                               cwd=root, env=env, check=True, timeout=90, stdout=log, stderr=log)
            yield process
        finally:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()


@contextlib.contextmanager
def lm_studio(share):
    """Install the verified headless server in this disposable guest only."""
    root = Path.home() / "freely-test-server"
    profile = Path.home() / ".lmstudio"
    if profile.exists() or (Path.home() / ".lmstudio-home-pointer").exists():
        raise RuntimeError("Expected an empty LM Studio guest")
    root.mkdir()
    model = root / "qwen2.5-0.5b-instruct-q4_k_m.gguf"
    shutil.copyfile(share / "answer.gguf", model)
    env = dict(os.environ, CI="true", NO_COLOR="1", LMS_BOOTSTRAP_INSTALL_SH="1")
    with (root / "fixture.log").open("wb") as log:
        def run(*args, timeout=120):
            return subprocess.run(args, cwd=root, env=env, check=True, timeout=timeout,
                                  stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=log).stdout

        run("/usr/bin/tar", "-xzf", share / "llmster.tar.gz")
        run("/usr/bin/codesign", "--verify", "--strict", root / "llmster")
        run("/usr/bin/codesign", "--verify", "--strict", root / ".bundle/lms")
        run(root / "llmster", "bootstrap")
        installed = profile / "llmster/0.1.2-1"
        cli = profile / "bin/lms"
        env.pop("LMS_BOOTSTRAP_INSTALL_SH")
        with subprocess.Popen([installed / "llmster"], env=env, cwd=installed, stdin=subprocess.DEVNULL,
                              stdout=log, stderr=log) as daemon:
            try:
                info = profile / ".internal/http-server.json"
                env["LMS_API_SERVER_INFO_PATH"] = str(info)
                deadline = time.monotonic() + 65
                while daemon.poll() is None and time.monotonic() < deadline:
                    if info.is_file() and b"llama.cpp-mac-arm64-apple-metal-advsimd@2.83.0" in run(cli, "runtime", "ls"):
                        break
                    time.sleep(.5)
                else:
                    raise RuntimeError("No pinned LM Studio engine available in the guest")
                run(cli, "import", model, "--symbolic-link", "--user-repo", "freely-fixture/qwen25-05b", "--yes")
                deadline = time.monotonic() + 20
                while time.monotonic() < deadline:
                    if any(row.get("modelKey") == "qwen25-05b" for row in json.loads(run(cli, "ls", "--llm", "--json"))):
                        break
                    time.sleep(.3)
                else:
                    raise RuntimeError("LM Studio did not index the model")
                run(cli, "load", "qwen25-05b", "--yes", "--gpu", "off", "--context-length", "2048",
                    "--identifier", "freely-hosted-qwen25-05b-q4-k-m")
                run(cli, "server", "start", "--bind", "127.0.0.1", "--port", "1234")
                yield daemon
            finally:
                daemon.terminate()
                try:
                    daemon.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    daemon.kill()
