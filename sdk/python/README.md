# kiri-plugin-sdk

Zero-dependency Python SDK for building Kiri plugins.

Documentation: https://developer.runkiri.com/plugins/wasm-sdk/

## Install

```sh
pip install kiri-plugin-sdk
```

## Example

```python
import kiri_plugin_sdk as kiri


def handle(job, host):
    if job["kind"] == "check":
        ref = job.get("ref", "")
        if ":" not in ref.rsplit("/", 1)[-1] or ref.endswith(":latest"):
            return kiri.block("Pin an explicit tag or @sha256: digest.")
        return kiri.allow()
    return {}


if __name__ == "__main__":
    kiri.run(handle)
```
