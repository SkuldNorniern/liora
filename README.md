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
- Speed in small hot code. Tight loops and calls are still several times slower than in Node

## Use

```bash
cargo build --release
liora run script.js     # the script needs a main() function
liora test262 --all
liora --help            # every command and option
```

`tokens`, `ast`, `hir` and `bc` print each step of the compiler.

## Source

- `src/frontend` lexer, parser, early errors
- `src/ir` lowering to the intermediate form and bytecode
- `src/vm` interpreter
- `src/vm/native` JIT, bytecode to machine code through Lamina
- `src/runtime` heap, garbage collector and built-ins
- `src/realm` globals, modules, and the built-ins written in JavaScript
- `src/wasm` WebAssembly
- `src/backend` Lamina IR dump, and the older JIT behind `--jit`

## License

Apache-2.0
