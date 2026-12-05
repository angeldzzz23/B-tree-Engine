# B+ Tree Engine

I just finished reading *Database Internals* and wanted to mess around with B+ trees in Rust. I wanted to see what happens when a leaf fills up, how a lookup finds the right page on disk, and what happens if the database crashes halfway through a split.

So far it does `put`, `get`, `delete`, and ordered `scan`. It stores everything in 4 KiB pages and has a small buffer pool and a write-ahead log.

## Try it out

```sh
cargo test
```

To run just the test that interrupts a root split and reopens the database:

```sh
cargo test root_split_recovers_at_each_commit_boundary
```
