# Kiri Plugin SDK for Go

Zero-dependency Go SDK for building Kiri plugins.

Documentation: https://developer.runkiri.com/plugins/wasm-sdk/

## Install

```sh
go get github.com/libracoder/kiri/sdk/go@latest
```

## Example

```go
package main

import (
	"strings"
	kiri "github.com/libracoder/kiri/sdk/go"
)

func main() {
	_ = kiri.Run(func(job kiri.Job, host *kiri.Host) (any, error) {
		if job.Kind == "check" && (strings.HasSuffix(job.TargetRef, ":latest") || !strings.Contains(job.TargetRef, ":")) {
			return kiri.Block("Pin an explicit tag or @sha256: digest."), nil
		}
		return kiri.Allow(), nil
	})
}
```
