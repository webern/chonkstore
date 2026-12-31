# chonkstore

chonkstore keeps data that is too large for git in a bucket, where every object is named by the
sha256 of its bytes. Git holds small lock files that say which objects a commit needs.

## Install

```sh
cargo install chonkstore
```

## Build

- `make help` lists the targets.
- `make test-fast` runs the tests to use after every edit; `make test` adds the slow ones.
