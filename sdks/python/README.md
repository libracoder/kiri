# kiri_box

Python for `kiri box`: agent sandboxes on a Mac, one small VM per box. No
dependencies; Python 3.9 or newer.

```python
from kiri_box import Box

with Box.create(allow_hosts=["dl-cdn.alpinelinux.org"]) as box:
    box.exec("apk", "add", "curl").check()
    print(box.sh("curl -sI https://dl-cdn.alpinelinux.org | head -1").stdout)
```

Boxes are made and removed with the `kiri` command (on PATH, or set
`KIRI`); commands and files go straight to the box's socket.

Tests run against real boxes and are skipped when kiri isn't found:

    KIRI=/path/to/kiri python3 -m unittest discover -s sdks/python/tests
