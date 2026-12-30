# Liora

JavaScript engine in Rust. Machine code comes from [Lamina](https://github.com/SkuldNorniern/lamina).

[Celeris](https://github.com/SkuldNorniern/celeris) runs its page scripts on it, and it works alone from command line too. This is only the engine. Files, network and other host APIs go to [Shiora](https://github.com/SkuldNorniern/shiora) later.

Still in development. Currently passes 53,367 of 54,111 test262 tests (98.6%, December 2026).

Most of the language works, also `Temporal`, `Intl`, `using`, `Atomics`, `ShadowRealm` and WebAssembly. Memory is garbage collected.

Code starts in the interpreter, and when a function gets hot the JIT compiles it. If the JIT doesn't know what to do it goes back to the interpreter.

No TypeScript yet. `liora run` can't run module files yet either, only the library can.

## Use

```bash
cargo build --release
liora run script.js     # the script needs a main() function
liora test262 --all
liora --help
```

`tokens`, `ast`, `hir` and `bc` print each step of the compiler.

## Speed and memory

Memory is mostly lower than Node. Speed is not there yet, calls and tight loops are the slow part because locals still live in memory. Working on it.

| | Liora | Node | Bun | Liora mem | Node mem | Bun mem |
|---|---|---|---|---|---|---|
| sort 300k numbers with comparator | 0.07s | 0.09s | 0.12s | 35MB | 63MB | 55MB |
| 200k `try`, half of them throw | 0.27s | 0.33s | 0.15s | 38MB | 59MB | 182MB |
| regex replace and match | 0.03s | 0.03s | 0.02s | 13MB | 45MB | 38MB |
| 1M generator steps | 0.09s | 0.04s | 0.03s | 13MB | 51MB | 66MB |
| n-body | 0.10s | 0.03s | 0.02s | 14MB | 51MB | 43MB |
| JSON parse and stringify | 0.64s | 0.36s | 0.23s | 30MB | 51MB | 88MB |
| make 1M objects and keep them | 0.39s | 0.18s | 0.16s | 173MB | 204MB | 164MB |
| split, map and join text | 0.32s | 0.11s | 0.11s | 68MB | 52MB | 106MB |
| 2M class method calls | 0.43s | 0.02s | 0.02s | 12MB | 50MB | 43MB |

Best of 3 with startup, memory is the peak, on Ryzen 7 5800X and Linux. Node 24.14, Bun 1.3.10.

## License

Apache-2.0
