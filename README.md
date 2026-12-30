# Liora

JavaScript engine written in Rust, on [Lamina](https://github.com/SkuldNorniern/lamina).

It runs the page scripts of [Celeris](https://github.com/SkuldNorniern/celeris), and it also works alone from the command line. Liora is only the engine. Host APIs like files and network belong to [Shiora](https://github.com/SkuldNorniern/shiora), the runtime planned on top of it.

Status: in development. A full test262 run passes 53,367 of 54,111 tests (98.6 %, December 2026).

## What works

- Classes, modules, generators, async code, proxies, regular expressions, typed arrays, `using`, and nearly all built-in objects
- `Temporal` and `Intl`
- `SharedArrayBuffer`, `Atomics` and `ShadowRealm`
- WebAssembly modules
- Garbage collection, mark and sweep

Functions start in an interpreter. Hot ones become machine code through Lamina. Code the JIT cannot handle goes back to the interpreter.

Not there yet:

- TypeScript
- Module files in `liora run`. They work only through the library and test262

## Speed and memory

Small programs, whole process with startup, best of 3 runs. Ryzen 7 5800X, Linux, Node 24.14, Bun 1.3.10, December 2026.

| Seconds | Liora | Node | Bun |
|---|---|---|---|
| Sort 300,000 numbers with a comparator | 0.07 | 0.09 | 0.12 |
| 200,000 `try` turns, half of them throw | 0.27 | 0.33 | 0.15 |
| Regex replace and match | 0.03 | 0.03 | 0.02 |
| 1,000,000 generator steps | 0.09 | 0.04 | 0.03 |
| JSON parse and stringify | 0.64 | 0.36 | 0.23 |
| Make and keep 1,000,000 objects | 0.39 | 0.18 | 0.16 |
| N-body floating point math | 0.10 | 0.03 | 0.02 |
| 2,000,000 class method calls | 0.43 | 0.02 | 0.02 |

| Peak memory | Liora | Node |
|---|---|---|
| Class method calls | 12 MB | 50 MB |
| JSON parse and stringify | 30 MB | 51 MB |
| Make and keep 1,000,000 objects | 173 MB | 206 MB |
| Split, map and join text | 68 MB | 52 MB |

Small programs start with much less memory than Node. Short calls and tight loops are the slowest part, because locals still live in memory and not in registers. That is being worked on.

What keeps it small and quick:

- A value is 16 bytes and an object 48, without its properties
- Objects with the same keys share one key table
- Compiled code remembers where it found a property, and which function it called
- Small blocks are reused per thread, without going to the system allocator

## Use

```bash
cargo build --release
liora run script.js     # the script needs a main() function
liora test262 --all
liora --help            # every command and option
```

`tokens`, `ast`, `hir` and `bc` print each step of the compiler.

## License

Apache-2.0
