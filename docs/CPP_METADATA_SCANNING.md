# C++ Implementation Guide: Fast File Metadata Scanning + Metadata Database

This document specifies how to implement peak-fm's file metadata scanning and
metadata-database architecture in C++. It is written for an implementing agent:
each section states requirements, the reference behavior in this repository,
concrete C++ approaches, and acceptance criteria.

Reference implementation (Rust) in this repo:

| Concern | File |
|---|---|
| Per-directory listing (stat metadata) | `src/fs/scan.rs` (`read_dir_filtered`) |
| Parallel recursive scan (names only) | `src/fs/scan.rs` (`spawn_recursive_scan`) |
| Streaming results into the UI | `src/core/search.rs` (`poll_scanner`) |
| Deep metadata extraction | `src/core/audio/metadata.rs` |
| Metadata database (SQLite cache) | `src/core/audio/db.rs` |
| Incremental DB sync orchestration | `src/app/audio.rs` (`build_database_silent`) |
| Display formatting | `src/ui/format.rs` |

## Core principles

The architecture is **tiered laziness**. Never fetch more metadata than the
current view needs; everything expensive runs off the UI thread and streams
back incrementally.

1. **Tier 1 — visible directory**: full stat metadata (size, mtime, mode/attrs),
   but only for the single directory on screen.
2. **Tier 2 — recursive scan**: names and file-type only, taken from the
   directory-enumeration record itself (zero per-file stat calls), walked in
   parallel, streamed over a bounded channel.
3. **Tier 3 — deep (content) metadata**: requires opening files, so it lives
   behind a persistent SQLite cache validated by `(size, mtime)` and is only
   re-extracted for files that changed.

---

## Tier 1: Directory listing

### Data model

Keep entries compact; avoid one heap allocation per field.

```cpp
enum class EntryKind : uint8_t { File, Directory, Symlink };

struct Entry {
    std::u8string name;      // file name only, not the full path
    EntryKind     kind;
    uint64_t      size;
    int64_t       mtimeNs;   // nanoseconds since epoch
    uint32_t      mode;      // POSIX mode bits or Win32 attribute bits
};
```

For large result sets (Tier 2), go further: intern names in a string arena and
store a `parentIdx` into the entry vector instead of full path strings. Full
paths are reconstructed on demand by walking parent indices. This cuts memory
several-fold and improves cache locality during sort/filter.

### Enumeration — Windows

One enumeration call already returns all Tier-1 metadata. A directory listing
must issue **zero** per-file syscalls:

```cpp
WIN32_FIND_DATAW fd;
HANDLE h = FindFirstFileExW((dir + L"\\*").c_str(),
                            FindExInfoBasic,              // skip short names: faster
                            &fd, FindExSearchNameMatch,
                            nullptr, FIND_FIRST_EX_LARGE_FETCH); // 64KB kernel batches
if (h == INVALID_HANDLE_VALUE) return errorFor(GetLastError());
do {
    // fd.cFileName, fd.nFileSizeHigh/Low, fd.ftLastWriteTime,
    // fd.dwFileAttributes — Tier 1 complete, no extra stat.
    // Symlink: (attrs & FILE_ATTRIBUTE_REPARSE_POINT) &&
    //          fd.dwReserved0 == IO_REPARSE_TAG_SYMLINK
} while (FindNextFileW(h, &fd));
FindClose(h);
```

For very large directories, `GetFileInformationByHandleEx(dirHandle,
FileIdExtdDirectoryInfo, buf, 64 << 10)` returns whole batches per syscall.
Note: MSVC's `std::filesystem::directory_iterator` caches the find data, so
`entry.file_size()`/`last_write_time()` are free on Windows — portable
`std::filesystem` is an acceptable baseline; drop to Win32 only for hot paths.

### Enumeration — Linux/macOS

`readdir` gives `d_type` (file-vs-dir without a stat). When Tier-1 metadata is
needed, stat relative to the directory fd with a minimal field mask:

```cpp
DIR* d = fdopendir(dirfd);
while (dirent* de = readdir(d)) {
    bool isDir = de->d_type == DT_DIR;           // no stat needed for kind
    struct statx stx;
    statx(dirfd, de->d_name, AT_SYMLINK_NOFOLLOW | AT_STATX_DONT_SYNC,
          STATX_SIZE | STATX_MTIME | STATX_MODE, &stx);
}
```

Using the dirfd avoids re-resolving the full path per file. For directories
with tens of thousands of entries, batch the `statx` calls through **io_uring**
(`IORING_OP_STATX`) — thousands of stats in flight with a handful of syscalls.
Handle `d_type == DT_UNKNOWN` (some filesystems) by falling back to `statx`.

### Sorting

**Finding from this repo (bug class to avoid):** the original comparator called
`to_lowercase()` on *both names inside every comparison* — O(n log n) string
allocations per sort. Precompute one case-folded key per entry, sort an index
permutation, then apply it:

```cpp
std::vector<std::u8string> keys(entries.size());
for (size_t i = 0; i < entries.size(); ++i) keys[i] = caseFold(entries[i].name);

std::vector<uint32_t> order(entries.size());
std::iota(order.begin(), order.end(), 0u);
std::sort(order.begin(), order.end(), [&](uint32_t a, uint32_t b) {
    bool ad = entries[a].kind == EntryKind::Directory;
    bool bd = entries[b].kind == EntryKind::Directory;
    if (ad != bd) return ad;                 // directories first
    return keys[a] < keys[b];
});
applyPermutation(entries, order);            // gather permutation, swap-based
```

On Windows, `CompareStringOrdinal(..., TRUE)` gives explorer-like
case-insensitive ordering; `LCMapStringEx` with `LCMAP_SORTKEY` produces
precomputable sort keys.

---

## Tier 2: Parallel recursive scan

### Requirements

- Collect `{relative display path, is_dir}` only. **No stat calls** — file
  type comes from the enumeration record (`d_type` / `dwFileAttributes`).
- Prune before descending: hidden dirs (unless enabled), ignore rules,
  depth cap (reference uses depth 10).
- One walk, parallel from the start, one walker per CPU core.
- Results stream over a **bounded** queue (reference capacity: 20,000) so
  walkers block instead of buffering unboundedly if the consumer falls behind.
- The caller synchronously drains an initial batch (reference: up to 2,048
  entries **or** a 100 ms deadline, whichever first) so the UI renders
  instantly, then keeps draining incrementally.

### Finding from this repo (design simplification)

The original implementation walked the tree **twice**: a serial walk for the
first 2,048 entries, then a fresh parallel walk of everything with a
`HashSet<PathBuf>` to deduplicate against the initial batch. We replaced it
with a single parallel walk started immediately on a background thread, with
the calling thread draining the first N entries from the same channel under a
deadline. This removed the double traversal and the dedup set, parallelized
the startup phase, and — importantly — **capped worst-case startup latency**:
the old serial phase could block indefinitely on a slow network filesystem;
the deadline bounds it. Implement the single-walk design directly.

### Walker

Unit of work = one directory. Workers enumerate it, push subdirectories back
into the work pool, and emit file entries to the results queue:

```cpp
class ParallelWalker {
    struct DirJob { uint32_t parentIdx; int depth; /* handle or path */ };

    std::mutex mu;
    std::condition_variable cv;
    std::deque<DirJob> work;
    size_t inFlight = 0;                 // queued + being processed
    std::atomic<bool> cancelled{false};
    BoundedQueue<ScanEntry>& out;        // capacity ~20k; push() blocks when full

    void worker() {
        while (auto job = pop()) {       // blocks; returns nullopt when
                                         // inFlight == 0 (wakes all) or cancelled
            for (auto& e : enumerate(*job)) {
                if (pruned(e, *job)) continue;                  // prune FIRST
                if (e.isDir && job->depth < kMaxDepth) push({e, job->depth + 1});
                if (!out.push(makeScanEntry(e, *job))) {        // consumer gone
                    cancelled = true; break;
                }
            }
            finishJob();                 // --inFlight; if 0, cv.notify_all()
        }
    }
};
```

Completion protocol: when the last worker finishes and the work queue is
empty, close the results queue. The consumer treats "queue closed and drained"
as scan complete (the Rust reference uses channel disconnection for this).

Startup protocol:

```cpp
// Caller thread:
auto deadline = steady_clock::now() + 100ms;
std::vector<ScanEntry> initial;
while (initial.size() < 2048) {
    auto e = queue.popUntil(deadline);            // pop with absolute deadline
    if (e.status == PopStatus::Timeout) return {initial, /*live*/ true};
    if (e.status == PopStatus::Closed)  return {initial, /*live*/ false};
    initial.push_back(std::move(*e.value));
}
return {initial, true};
```

### Consumer contract (UI thread)

Drain per frame with a budget so a burst never blocks a render:

```cpp
// Each frame: time-boxed drain (preferable to a fixed count — adapts to
// machine speed). Reference uses a 20k count cap.
auto stop = steady_clock::now() + 2ms;
while (steady_clock::now() < stop) {
    auto e = queue.tryPop();
    if (!e) break;
    index.add(std::move(*e));            // feed matcher / list model
}
```

### Pruning rules (match reference semantics)

- Skip the root itself.
- Skip internal bookkeeping filenames (app-specific).
- Hidden = name starts with `.` (also check `FILE_ATTRIBUTE_HIDDEN` on
  Windows — an improvement over the reference, which only checks the dot).
- Depth cap prevents runaway trees; make it configurable.
- Gitignore support is genuinely hard to reimplement correctly (the reference
  outsources it to a mature library). Either keep pruning simple (hidden dirs,
  name blacklist like `node_modules`/`target`, depth cap — most of the win) or
  vendor a tested gitignore matcher. Do not hand-roll one casually.

---

## Tier 3: Deep metadata + database

Content-level metadata (audio properties in the reference: sample rate,
channels, embedded description) requires opening files. It must never run on
the UI thread and must be cached persistently.

### Database

SQLite, one database per scan root. The DB filename is a content hash (the
reference uses BLAKE3, first 16 hex chars) of the canonicalized root path,
stored under the app's config directory.

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous  = NORMAL;
PRAGMA cache_size   = -64000;      -- 64 MB
PRAGMA temp_store   = MEMORY;
PRAGMA mmap_size    = 268435456;   -- 256 MB

CREATE TABLE IF NOT EXISTS audio_files (
    id INTEGER PRIMARY KEY,
    file_path   TEXT UNIQUE NOT NULL,
    file_name   TEXT NOT NULL,
    description TEXT,
    sample_rate INTEGER,
    channels    INTEGER,
    size        INTEGER,          -- validity key, half 1
    mtime_ns    INTEGER           -- validity key, half 2
);
CREATE INDEX IF NOT EXISTS idx_file_path ON audio_files(file_path);

CREATE TABLE IF NOT EXISTS db_metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- db_metadata rows: 'complete' = 'true', 'completed_at' = unix seconds
```

Schema versioning: store a version in `PRAGMA user_version`. On open, if the
stored version is older than the code's version, drop and recreate the tables
— these are pure caches; losing them only costs a rescan. Never try to
migrate cache schemas in place.

Writes: use a **cached prepared statement executed per row inside a
transaction**:

```cpp
sqlite3_stmt* stmt;  // prepared once:
// INSERT OR REPLACE INTO audio_files
//   (file_path, file_name, description, sample_rate, channels, size, mtime_ns)
//   VALUES (?1,?2,?3,?4,?5,?6,?7)
for (auto& r : batch) { bindAll(stmt, r); sqlite3_step(stmt); sqlite3_reset(stmt); }
```

**Finding from this repo:** the original built multi-row `INSERT ... VALUES
(?,?,..),(?,?,..)` SQL strings, chunked to stay under SQLite's 999-parameter
limit, boxing every parameter. Inside a transaction, a single prepared
statement stepped per row is just as fast (SQLite's per-insert cost is
dominated by journaling, amortized by the transaction), removes the
parameter-limit gymnastics entirely, and — because it uses `INSERT OR
REPLACE` — doubles as the upsert needed for incremental sync. Use the
prepared-statement form from the start.

Commit cadence: batch ~500 rows per transaction commit; send a progress
callback every ~100 files.

### Incremental sync algorithm

**Finding from this repo (highest-impact change we made):** the original
"rebuild" dropped all tables and re-extracted metadata from every file, every
time, guarded only by an all-or-nothing `complete` flag. We changed it to an
incremental sync keyed by `(size, mtime_ns)`; a re-sync of a large library
where little changed now costs one stat per file instead of one open+parse per
file. Implement the incremental form directly:

```
sync(root, db):
  existing = db.path_index()            # map: path -> (size, mtime_ns), shared read-only
  db.mark_incomplete()                  # interrupted sync must not read as complete
  begin transaction

  # N walker threads (one per core), enumerate root recursively:
  for each audio file:
      (size, mtime) = stat from the walk          # cheap; often free on Windows
      if existing[path] == (size, mtime):
          emit Unchanged(path)                    # file never opened
      else:
          record = extract_metadata(path)         # open + parse (fast paths below)
          emit Extracted(record with size, mtime)

  # Single writer thread drains the channel:
  seen = {}
  for msg in channel:
      seen.add(path)
      if Extracted: batch.push(record)
      every 500: upsert batch; commit; begin

  upsert remaining batch
  delete rows whose path is in existing but not in seen     # stale files
  commit; db.mark_complete()
```

Key details:

- Extraction happens **inside the walker threads** (parallel); database writes
  happen on **one** writer thread (SQLite connections are not thread-safe by
  default, and a single writer batches better).
- The `existing` map is read-only during the walk — share it via
  `std::shared_ptr<const Map>`; no locking needed.
- A row only counts as unchanged when both stored `size` and `mtime_ns` are
  non-NULL and equal to the current values; NULL keys always re-extract.
- Track `seen` paths in the writer and delete `existing − seen` at the end so
  deleted files leave the index.
- Clear the completion marker at sync start, set it only after the final
  commit. Loading code trusts the cache only when the marker is set.
- Report both totals: `N files, M updated` — users need to see that the sync
  was incremental.

### Cold-start load path

If a complete DB exists for the root: stream rows from SQLite on a background
thread in large batches (reference: 50,000 rows via `LIMIT ?1 OFFSET ?2`) into
the same bounded-queue/per-frame-drain machinery. Zero filesystem access.
Otherwise fall back to a names-only Tier-2 walk for immediate UI, and run the
sync silently in parallel.

### Format-specific fast paths

Generic tag/probe libraries (TagLib etc.) are the fallback, not the default.
For formats you control, parse the header directly. Reference WAV fast path:
read the RIFF header, iterate chunk headers, capture 16 bytes of `fmt ` and
the first 256 bytes of `bext` (description), skip everything else. Respect
2-byte chunk padding.

**Finding from this repo:** the hand-rolled parser originally issued raw
unbuffered reads and seeks — 3+ syscalls per chunk. Wrap the file in a
buffered reader (64 KB) whose relative-seek keeps the buffer for short skips.
In C++: one `pread` of the first 64 KB into a buffer and parse chunks
in-memory, falling back to targeted `pread`s only if a needed chunk lies
beyond the prefix. One syscall for virtually every real file.

Fallback chain: format fast path → general tag library → decoder probe. Each
failure falls through; never let one unparseable file abort the sync.

Sanitize extracted strings (strip control characters, lossy-decode invalid
UTF-8) before they reach the UI or the database.

---

## Threading & lifetime rules

- UI thread never blocks on I/O. All scans/extraction on background threads.
- All cross-thread streams are bounded queues (backpressure, not OOM).
- Cancellation: closing/abandoning the consumer side of the queue must stop
  the producers (reference: send failure → walker quits). In C++, have
  `BoundedQueue::push` return false after `close()`, and check a
  `std::stop_token` in walker loops for prompt cancellation.
- Progress/completion travel through the same channels as data (typed
  messages), not shared mutable state.

## Acceptance criteria

1. Listing a directory with 10k entries issues ≤ 1 metadata syscall per entry
   on POSIX and ~0 on Windows (enumeration data reused).
2. Recursive scan of a large tree: UI shows first results in ≤ ~100 ms
   regardless of tree size or filesystem speed; scan continues streaming;
   memory stays bounded with a slow consumer.
3. Sort of 100k entries performs zero per-comparison string allocations.
4. Second metadata sync over an unchanged library opens zero files
   (stat-only) and completes an order of magnitude faster than the first.
5. Renamed/deleted files disappear from the index after a sync; modified files
   are re-extracted (validated by `(size, mtime_ns)`).
6. Killing the app mid-sync leaves the DB usable and marked incomplete; the
   next run redoes the sync rather than trusting partial data.
7. A DB from an older schema version is silently rebuilt, not corrupted.

## Test plan (mirror the reference tests)

- Round-trip: upsert records → read back (no DB ids leaked to callers).
- Upsert replaces rather than duplicates on same path.
- Path index + delete_paths support the incremental flow.
- `mark_incomplete` clears the completion marker.
- Old `user_version` triggers drop-and-recreate.
- Recursive scan test: initial batch + drained receiver together cover the
  whole tree, regardless of timing (the split is timing-dependent — test the
  union, not the split).
- Header parser: truncated/short chunks must return "no metadata", never
  crash or over-read (the reference had a fixture for a short `bext` chunk).

## Further improvements (not yet in the reference)

Ranked by impact for a C++ implementation:

1. **Filesystem change notification** — `ReadDirectoryChangesW` /
   `inotify`/`fanotify` / `FSEvents` to keep listings and the DB live instead
   of rescan-on-demand. On NTFS, the **USN journal** additionally allows
   catching up on changes that happened while the app wasn't running.
2. **Viewport-priority extraction** — feed the extractor from a priority queue
   keyed by distance-from-viewport so visible rows resolve first.
3. **Path interning / parent-index tree** for Tier-2 results (described above).
4. **io_uring-batched statx** on Linux for Tier-1 metadata of huge directories.
5. **MFT/USN full-volume enumeration** (Windows) if whole-drive indexing is
   ever needed — orders of magnitude faster than tree walking; this is the
   Everything/WizTree approach. Overkill for per-directory browsing.

## Real-world validation (2026-08-18)

A cold (no pre-existing database) sync of a 211,868-file WAV sound-effects
library on NVMe completed in ~41 s (~5,200 files/s), producing a 156 MB
SQLite index; 211,763 files yielded properties and 187,629 had BWF
descriptions. This confirms the per-file budget of the design: open + one
~64 KB buffered header read + in-memory chunk parse, across all cores. Two
lessons for implementers:

- Cold first-builds are fast enough that users may assume a cache was used —
  report totals (`N files, M updated`) so genuine cold builds are
  distinguishable from incremental ones.
- Put the database in a **local** (non-roaming) app-data directory. This repo
  currently derives it from `dirs::config_dir()`, which on Windows is
  *Roaming* AppData — a 156 MB regenerable cache is the wrong thing to sync
  with a roaming profile, and users looking in `%LOCALAPPDATA%` (where the
  app's other files live) won't find it. In C++, use
  `FOLDERID_LocalAppData` / `$XDG_CACHE_HOME`.

## Changelog of improvements applied to this repo (2026-08-18)

Findings above marked "Finding from this repo" were discovered while making
these changes; all 103 tests and `cargo clippy -D warnings` pass.

- `src/fs/scan.rs`: `read_dir_filtered` now reuses `SortOption::Name`'s
  precomputed-key sort (was allocating two lowercase strings per comparison).
  `spawn_recursive_scan` rewritten as a single parallel walk with a
  deadline-bounded initial drain (was: serial walk of 2,048 entries, then a
  second full parallel walk deduplicated via `HashSet`). Startup latency is
  now capped at ~100 ms even on slow filesystems.
- `src/core/audio/db.rs`: schema gained `size`/`mtime_ns` validity columns and
  `PRAGMA user_version` migration (old caches drop and rebuild). String-built
  multi-row INSERT replaced by a cached prepared statement with
  `INSERT OR REPLACE`. Added `path_index()`, `delete_paths()`,
  `mark_incomplete()` for incremental sync. Removed the now-unused
  `rebuild_database()` (full drop) — resets go through schema versioning.
- `src/app/audio.rs`: `build_database_silent` is now an incremental sync —
  unchanged files (matching size+mtime) are never opened, stale rows are
  deleted, and the completion status reports `N files, M updated`. Walker
  thread count now follows `available_parallelism` (was hardcoded 8).
- `src/core/audio/metadata.rs`: WAV chunk parsers (`from_wav_fast`,
  `parse_bwf_description`) now read through a 64 KB `BufReader` using
  `seek_relative`, collapsing many tiny read/seek syscalls into a few
  buffered reads.
