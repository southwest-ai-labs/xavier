// Throwaway proof for ADR-056 section 7: encrypted chunks, playback by range, cut and renewal.
// Not product code. No runtime dependency beyond Playwright.
// Usage: CHROMIUM_PATH=<chrome> node docs/design/media-viewer-poc.mjs panel-ui/package.json @playwright/test <video.mp4>
import http from 'node:http'; import crypto from 'node:crypto'; import fs from 'node:fs';
import { createRequire } from 'node:module';
const req = createRequire(process.argv[2]); const { chromium } = req(process.argv[3] || 'playwright');
const CH = 256*1024, plain = fs.readFileSync(process.argv[4]), size = plain.length, hash = b=>crypto.createHash('sha256').update(b).digest('hex');
let dek = crypto.randomBytes(32), wrapped = Buffer.from(dek); // wrapped: lo que guarda el dueno
const enc = []; let t=performance.now();
for (let i=0;i*CH<size;i++){const n=crypto.randomBytes(12);const c=crypto.createCipheriv('aes-256-gcm',dek,n);c.setAAD(Buffer.from('pack1:'+i));enc.push([n,Buffer.concat([c.update(plain.subarray(i*CH,(i+1)*CH)),c.final()]),c.getAuthTag()]);}
const encMs=performance.now()-t;
const open=(i,k,ad=i)=>{const [n,c,g]=enc[i];const d=crypto.createDecipheriv('aes-256-gcm',k,n);d.setAAD(Buffer.from('pack1:'+ad));d.setAuthTag(g);return Buffer.concat([d.update(c),d.final()]);};
t=performance.now();const all=Buffer.concat(enc.map((_,i)=>open(i,dek)));const decMs=performance.now()-t;
let swap=false;try{open(1,dek,0)}catch{swap=true}
let lease={until:Date.now()+1e6}, key=dek; const log=[];
const srv=http.createServer((q,r)=>{
  if(q.url==='/'){r.setHeader('content-type','text/html');return r.end(`<video id=v muted width=640></video><script>const v=document.getElementById('v');
   window.start=t=>{v.src='/m?'+Math.random();v.currentTime=t||0;return v.play().then(()=>'ok',e=>e.name)};
   window.watch=()=>setInterval(async()=>{if(v.src&&!(await fetch('/lease')).ok){window.cutAt=v.currentTime;v.pause();v.removeAttribute('src');v.load();window.cut=performance.now()}},500)</script>`)}
  const ok=lease&&Date.now()<lease.until&&key;
  if(q.url==='/lease'){r.statusCode=ok?204:403;return r.end()}
  if(!ok){r.statusCode=403;return r.end()}
  const m=/bytes=(\d+)-(\d*)/.exec(q.headers.range||'bytes=0-');const a=+m[1],b=Math.min(size-1,m[2]?+m[2]:a+4*CH-1);
  const parts=[];for(let i=Math.floor(a/CH);i<=Math.floor(b/CH);i++)parts.push(open(i,key));
  const o=Math.floor(a/CH)*CH;r.writeHead(206,{'content-type':'video/mp4','accept-ranges':'bytes','cache-control':'no-store','content-range':`bytes ${a}-${b}/${size}`});r.end(Buffer.concat(parts).subarray(a-o,b-o+1));
}).listen(0,'127.0.0.1');
await new Promise(r=>srv.once('listening',r));
const br=await chromium.launch({executablePath:process.env.CHROMIUM_PATH,args:['--autoplay-policy=no-user-gesture-required']});
const p=await br.newPage();const W=ms=>new Promise(r=>setTimeout(r,ms));const st=()=>p.evaluate(()=>({t:+v.currentTime.toFixed(1),err:v.error?.code??null,buf:v.buffered.length?+v.buffered.end(v.buffered.length-1).toFixed(1):0}));
const out={MB:+(size/1e6).toFixed(1),chunks:enc.length,encMs:+encMs.toFixed(0),decMs:+decMs.toFixed(0),mismoArchivo:hash(all)===hash(plain),trozoCambiadoRechazado:swap};
await p.goto(`http://127.0.0.1:${srv.address().port}/`);
out.play=await p.evaluate(()=>start());await W(3000);out.reproduciendo=await st();
lease=null;key=null;                       // corte SIN vigilar: sigue lo ya bufferizado
await W(3000);out.corteSinVigilar_3s=await st();
lease={until:Date.now()+1e6};key=Buffer.from(wrapped);await p.evaluate(()=>{start();watch()});await W(2500);out.reabierto=await st();
lease=null;key=null;const c0=await p.evaluate(()=>performance.now());await W(1500);
out.corteVigilado=await p.evaluate(c0=>({ms:Math.round(window.cut-c0),t:+window.cutAt.toFixed(1),frames:v.readyState}),c0);
out.abrirCortado=await p.evaluate(()=>start().then(x=>x));
lease={until:Date.now()+1e6};key=Buffer.from(wrapped);out.pagarDeNuevo=await p.evaluate(()=>start(window.cutAt));await W(2000);out.continua=await st();
out.copiaConPermiso=(await (await fetch(`http://127.0.0.1:${srv.address().port}/m`)).arrayBuffer()).byteLength;
lease={until:Date.now()+800};await W(1700);out.vencido=await p.evaluate(()=>fetch('/m').then(r=>r.status));
console.log(JSON.stringify(out,null,1));await br.close();srv.close();
