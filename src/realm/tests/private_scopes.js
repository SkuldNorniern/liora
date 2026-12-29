class A {
  #x = 1;
  ax() { return this.#x; }
  static make() {
    return class extends A { #x = 2; bx() { return this.#x; } pad() { return 'a body long enough to be dropped and read again when it is called'; } };
  }
}
var Late = A.make();
var Script = (0, eval)('(class extends A { #x = 3; bx() { return this.#x; } })');
var Made = new Function('A', 'return class extends A { #x = 4; bx() { return this.#x; } }')(A);
console.log([Late, Script, Made].map(C => new C()).map(o => o.ax() + ':' + o.bx()).join());

class T {
  text() { return `${this.#later()} ${`${this.#field}`} ${(() => #field in this)()}`; }
  nested() { return `${new (class { #field = 'inner'; get() { return this.#field; } })().get()} ${this.#field}`; }
  #field = 'field';
  #later() { return 'later'; }
}
console.log(new T().text(), new T().nested());
try { new Function('class Q { m() { return `${this.#none}`; } }'); console.log('read'); } catch (e) { console.log(e.name); }
