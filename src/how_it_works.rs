//! Compression architecture and archive I/O.
//!
//! The raw DEFLATE API and ZIP writer share one encoder. Both use independent
//! input chunks of up to 1 MiB. The raw API can add zlib or gzip framing, while
//! ZIP handles metadata, chunk indexes, and CRCs separately.
//!
//! Reader-based compression and writer-based compression without explicit
//! flushes use the same 1 MiB boundaries. Flushing an encoder writer emits
//! pending input as a byte-aligned non-final fragment and flushes the output
//! writer. Empty flushes emit no blocks. Matching history starts anew at each
//! fragment, so frequent flushes may reduce compression ratio.
//!
//! # Entry list before bytes
//!
//! Compression starts by turning input paths into an ordered list of directory
//! and file entries. `collect_dir` walks each directory, records a directory
//! entry (including empty directories), sorts children by their path text and
//! recurses. Root paths are checked with `symlink_metadata`; children use the
//! directory entry's file type, so a normal recursive walk does not need an
//! extra stat call per item. Symlinks and non-regular files are rejected.
//!
//! Names are normalized to forward slashes. Leading `/` and `./` are removed,
//! `..` components are refused, and the archive path itself cannot appear in the
//! input set. Everything after discovery writes entries in this same order, so
//! worker completion order never affects the archive.
//!
//! # Three compression paths
//!
//! The archive writer chooses a path per member:
//!
//! - Level 0 and empty files use stored entries. Bytes are copied through
//!   fixed-size buffers while CRC-32 is updated; the local header is rewritten
//!   with the final CRC and sizes.
//! - Files up to 1 MiB go through the small-file path. Consecutive small files
//!   can share one `Encoder` and input buffer. When multiple workers are requested
//!   and the whole input is at most 32 MiB of small files, scoped threads
//!   compress files independently (up to 32 workers), with one `Encoder` and one
//!   reusable input buffer per thread. Results are stored by file index and
//!   written in the original entry order.
//! - Larger files are split into 1 MiB chunks. Chunks are read at known offsets,
//!   queued to the bounded worker pool, and written back through a reorder
//!   buffer. Non-final fragments end on a byte boundary; only the last chunk
//!   carries the final block.
//!
//! If a member's compressed output is not smaller than the original, the writer
//! rewinds to the data start, copies the raw bytes instead, truncates the file
//! at the stored end, and rewrites the local header with method 0.
//!
//! # Match discovery
//!
//! The encoder uses a 32 KiB DEFLATE window and bounded hash-chain searches.
//! The general matcher tracks four-byte prefixes, long-match candidates and
//! recent short matches. Generation tags distinguish positions from previous
//! chunks without clearing all lookup tables for every input.
//!
//! At level 9, large chunks may use specialized parsers selected by samples
//! of their byte distribution. The tiled single-chain path reduces chain
//! traversal; the learned-record and wide-six matchers handle repetitive
//! structured data. Candidate matches must still be representable as standard
//! DEFLATE length/distance tokens. The decoder does not require content-type
//! hints or proprietary transforms.
//!
//! A periodic strategy handles short repeating sequences, and high-entropy
//! regions can bypass probing and use stored blocks. A backward coalescing
//! pass may adjust literal/match boundaries without another chain search.
//!
//! # Exact-cost block planning
//!
//! The token stream is divided into candidate ranges. The planner computes
//! coded costs from symbol frequencies, including code lengths, dynamic tree
//! headers, length/distance extra bits and block overhead. Large ranges use
//! observed distribution changes and exact cost comparisons when choosing
//! boundaries and merging adjacent ranges. Fixed and dynamic Huffman blocks
//! compete with stored blocks; mixed ranges account for alignment costs.
//!
//! Code lengths are limited with a compact length-limited builder. The emitter
//! writes canonical codes, run-length encoded trees, and combines length,
//! distance, and extra bits into one 64-bit value for the word writer. Lookup
//! tables hold distance-extra costs and packed distance codes, keeping the hot
//! probe and emit paths free of repeated logarithm calculations.
//!
//! # The chunk index in the local header
//!
//! A DEFLATE member larger than 1 MiB stores one local header followed by a
//! normal DEFLATE stream built from independently compressed chunks. When the
//! chunk table fits, the local header carries a private extra field (id `0xCAFE`,
//! magic `0x5A465A31`) with the chunk size, chunk count, and one compressed
//! length per chunk. The header is written with placeholder sizes, then
//! rewritten after all chunks have been written. ZIP64 extra fields are added
//! when 32-bit sizes or offsets are not enough.
//!
//! Standard readers ignore the unknown extra field and inflate the concatenated
//! stream. For DEFLATE members with a valid table, ffzip-rs hands each compressed
//! chunk to a worker in parallel, then checks every inflated chunk length and
//! the member's total size and CRC. Other members use ordinary extraction.
//!
//! # Buffers, queues, and extraction
//!
//! The worker pool uses bounded synchronous channels for work and results.
//! Workers pull jobs through a shared receiver, create their encoder or direct
//! zlib-rs inflater on first use, and return their input buffer to a free list
//! so buffer allocation stays bounded by the in-flight window (worker count
//! plus two). A reorder buffer holds out-of-order results until the writer asks
//! for the next index.
//!
//! Extraction first validates the central directory and end-of-archive records,
//! including the ZIP64 locator and record when present. Entry names are checked
//! under the canonical output directory, symlinks are refused, and local-header
//! data offsets and central-directory bounds are validated before reading payload
//! bytes. Small DEFLATE entries (at most 1 MiB) and chunked entries with a valid
//! ffzip table are inflated in parallel; everything else goes through a streaming
//! serial inflater with fixed buffers. Each output is written to a temporary file
//! in its destination directory and renamed only after size and CRC checks pass.
