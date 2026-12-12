"""Kiri's sandbox bridge for Modal: Modal Sandboxes behind the HTTP every bridge
speaks (see src/providers/bridge.rs). Deploy it to your own workspace:

    modal secret create kiri-sandbox-bridge KIRI_BRIDGE_TOKEN=<random>
    modal deploy bridge.py
"""

import base64
import hmac
import os

import modal

app = modal.App("kiri-sandbox-bridge")
web_image = modal.Image.debian_slim().pip_install("fastapi[standard]")

SANDBOX_APP = "kiri-sandboxes"
TTL_SECS = 300


@app.function(image=web_image, secrets=[modal.Secret.from_name("kiri-sandbox-bridge")])
@modal.concurrent(max_inputs=50)
@modal.asgi_app()
def web():
    from fastapi import Depends, FastAPI, HTTPException, Request, Response
    from fastapi.security import HTTPAuthorizationCredentials, HTTPBearer

    bearer = HTTPBearer()

    def authorized(c: HTTPAuthorizationCredentials = Depends(bearer)):
        if not hmac.compare_digest(c.credentials, os.environ["KIRI_BRIDGE_TOKEN"]):
            raise HTTPException(401)

    api = FastAPI(dependencies=[Depends(authorized)])

    def lookup(id: str) -> modal.Sandbox:
        try:
            sb = modal.Sandbox.from_id(id)
            sb.poll()
            return sb
        except (modal.exception.NotFoundError, modal.exception.InvalidError):
            raise HTTPException(404)

    # Plain `def` handlers: FastAPI runs them on its threadpool, where Modal's blocking calls belong.
    @api.post("/sandboxes")
    def create(body: dict):
        image = modal.Image.from_registry(body["image"]) if body.get("image") else modal.Image.debian_slim()
        sb = modal.Sandbox.create(
            "sleep", "infinity",
            app=modal.App.lookup(SANDBOX_APP, create_if_missing=True),
            image=image,
            env=body.get("env") or None,
            timeout=body.get("timeout_secs") or TTL_SECS,
        )
        return {"id": sb.object_id}

    @api.get("/sandboxes/{id}")
    def status(id: str):
        return {"state": "running" if lookup(id).poll() is None else "gone"}

    @api.delete("/sandboxes/{id}", status_code=204)
    def destroy(id: str):
        lookup(id).terminate()

    @api.post("/sandboxes/{id}/exec")
    def exec_(id: str, body: dict):
        p = lookup(id).exec(
            *body["cmd"],
            workdir=body.get("cwd"),
            env=body.get("env") or None,
            timeout=body.get("timeout_secs"),
            text=False,
        )
        stdout, stderr = p.stdout.read(), p.stderr.read()
        p.wait()
        return {
            "exit_code": p.returncode,
            "stdout": base64.b64encode(stdout).decode(),
            "stderr": base64.b64encode(stderr).decode(),
        }

    @api.get("/sandboxes/{id}/file")
    def read_file(id: str, path: str):
        try:
            return Response(lookup(id).filesystem.read_bytes(path), media_type="application/octet-stream")
        except FileNotFoundError:
            raise HTTPException(404)

    @api.put("/sandboxes/{id}/file", status_code=204)
    async def write_file(id: str, path: str, request: Request):
        data = await request.body()
        import anyio

        await anyio.to_thread.run_sync(lambda: lookup(id).filesystem.write_bytes(data, path))

    return api
