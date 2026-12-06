# canvas-confetti, vendored

The confetti when someone stars Kiri on GitHub from the window. This file is
the published browser build of `canvas-confetti@1.9.4`
(dist/confetti.browser.js), trimmed as below, and assemble.rs splices it into
the window's page. The page draws it on a canvas of its own with `useWorker:
false`, since the window's policy allows no workers.

| File | SHA-256 |
|---|---|
| confetti.browser.js as published | 49f4bcbc56e7ceb5c3d25d13db1d0da965b6cd1c8a54a707bb055be0685b0a95 |
| confetti.browser.js here | a1f948c1f48aa8514f62438ea8a1576cdea33b0c9db790c475eb80736c6e8e23 |

## What was taken out, and why

The page never uses the library's worker (it passes `useWorker: false`, and
the window's policy, `worker-src 'none'`, would refuse one), and the check on
new page code (scripts/ci/page-scan.py) flags a worker and messages to it as
new ways out of the page. So the worker path is gone, and with it three
comment lines that held web addresses. Only lines were removed (and one
comment added at the top saying so); nothing else changed, so drawing on a
canvas of the page's own works exactly as in 1.9.4:

- `canUseWorker`, the check whether a worker could be made.
- `getWorker`, which built the worker from the library's own source
  (`new Worker(URL.createObjectURL(new Blob([code])))`) and talked to it with
  `postMessage` (fire, init, reset).
- In `confettiCannon`: `shouldUseWorker` and `worker`; `initialized` now
  starts false (it read `canvas.__confetti_initialized`, which only the worker
  path set); and the `if (worker)` branches in `fire` (handing the canvas to
  the worker, firing and resizing through it) and in `fire.reset`.
- The comments `// see https://github.com/catdad/canvas-confetti/issues/209`,
  `// see https://developer.mozilla.org/en-US/docs/Web/API/DOMMatrix/DOMMatrix`
  and `// see https://nolanlawson.com/2022/04/08/the-struggle-of-using-native-emoji-on-the-web/`.

What is left that names a worker (the `isWorker` and `workerSize` arguments,
the default export's `useWorker: true`, one TODO) is never reached in a page:
`isWorker` is always false here, and nothing calls the default export.

ISC licence: LICENSE here, and in the repository's NOTICE.

To update: download the same path from https://unpkg.com/canvas-confetti@<version>/,
take out the same parts again (check with
`python3 scripts/ci/page-scan.py origin/main HEAD`), update this table, and
run `cargo test -p kiri assemble` (the page's sanity checks) and
`python3 scripts/ui-test.py`.
