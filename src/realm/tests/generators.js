{
 let log=[]; function* g(a=log.push('a'), {b}={b:2}){ log.push('body'); yield a+b; }
 const i=g(); log.push('made'); log.push(i.next().value, i.next().done); console.log(log.join());
 try{ (function*({x}){})(); }catch(e){console.log(e.name)}
 try{ (async function*({x}){})(); }catch(e){console.log('sync',e.name)}
 class K{ async *m([a]=[5]){ yield a; } *[Symbol.iterator](n=2){ yield n; yield* [3,4]; } }
 console.log([...new K()].join());
 (async()=>{ for await (const v of new K().m()) console.log('m',v); const r=new K().m(); console.log(typeof r.next().then, (await r.return(8)).value); try{ await r.next.call({}) }catch(e){console.log(e.name)} })();
 const GF=Object.getPrototypeOf(function*(){}).constructor; const f=new GF('a','b=1','yield a*2; yield b'); console.log([...f(4)].join(), f.name, GF.name, String(f).slice(0,10));
 const AF=(async()=>{}).constructor; AF('x','return await x').call(null,9).then(v=>console.log('af',v, AF.name));
 console.log(Object.prototype.toString.call(async()=>{}), Object.prototype.toString.call(f), (async()=>{}) instanceof Function);
 const t=(function*(){ try{ yield 1 } finally { log.push('fin') } })(); t.next(); console.log(t.return(5).value, log.pop()); try{t.next.call(new K().m())}catch(e){console.log(e.message)}
 try{ new (function*(){})() }catch(e){console.log(e.name)}
 let n=0; for(const v of (function*(){ for(let i=0;i<300000;i++) yield i })()) n+=v; console.log(n);
 [1].forEach(function(){ const q=g(1,{b:1}); console.log(q.next().value) });
}
