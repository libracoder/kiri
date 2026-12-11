# @runkiri/plugin-sdk

Zero-dependency TypeScript and JavaScript SDK for building Kiri plugins.

Documentation: https://developer.runkiri.com/plugins/wasm-sdk/

## Install

```sh
npm install @runkiri/plugin-sdk
```

## Example

```ts
import { run, verdict } from "@runkiri/plugin-sdk";

await run(async (job) => {
  if (job.kind === "check" && (!job.ref?.includes(":") || job.ref.endsWith(":latest"))) {
    return verdict.block("Pin an explicit tag or @sha256: digest.");
  }
  return verdict.allow();
});
```
