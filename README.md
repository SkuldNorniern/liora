# Liora

JavaScript engine written in Rust, on [Lamina](https://github.com/SkuldNorniern/lamina).

It runs the page scripts of [Celeris](https://github.com/SkuldNorniern/celeris), and it also works alone from the command line.

Status: in development. A full test262 run passes 31,220 of 47,549 tests (65.7 %, December 2026).

## What works

- Classes, modules, generators, async code, proxies, regular expressions, typed arrays, and most of the built-in objects
- `Intl` for dates and numbers
- WebAssembly modules

Not there yet: garbage collection, `Temporal`, TypeScript. Code runs in an interpreter, and the Lamina JIT only takes trivial numeric functions for now.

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
- `src/runtime` heap and built-ins
- `src/realm` globals, modules, and the built-ins written in JavaScript
- `src/wasm` WebAssembly
- `src/backend` Lamina JIT

## License

Apache-2.0
