'use strict';
const $ = id => document.getElementById(id);
const main = $('main');

/* Semua teks dari disk masuk lewat textContent, tidak pernah lewat innerHTML. */
function h(tag, props, ...kids) {
  const [name, ...cls] = tag.split('.');
  const e = document.createElement(name || 'div');
  if (cls.length) e.className = cls.join(' ');
  for (const [k, v] of Object.entries(props || {})) {
    if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else if (k in e && k !== 'list') e[k] = v;
    else e.setAttribute(k, v);
  }
  e.append(...kids.flat(Infinity).filter(x => x != null && x !== false));
  return e;
}

let token = location.hash.slice(1);
if (token) { sessionStorage.diskmap = token; history.replaceState(null, '', '/'); } else token = sessionStorage.diskmap || '';

const S = { state: null, gen: 0, tab: 'map', dir: 0, over: null, apps: null, tips: null, dupes: null, busy: false,
  files: { q: '', kind: '', min: '0', older: '0', sort: 'size' }, picked: new Map(), rules: new Set() };

/* ---------- format ---------- */
const nf = new Intl.NumberFormat('id-ID');
function size(n) {
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (n >= 999.5 && i < 4) { n /= 1024; i++; }
  return (i && n < 99.95 ? n.toFixed(1).replace('.', ',') : Math.round(n)) + ' ' + u[i];
}
const date = s => s ? new Date(s * 1000).toLocaleDateString('id-ID', { day: 'numeric', month: 'short', year: 'numeric' }) : '';
const full = x => { const p = x.path ?? x.at; return p ? p.replace(/\\$/, '') + '\\' + x.name : x.name; };
const shade = cold => 'c' + Math.min(4, Math.floor(cold / 20));

/* ---------- komunikasi ---------- */
async function api(path, body) {
  const r = await fetch('/api/' + path, {
    method: body === undefined ? 'GET' : 'POST', body,
    headers: { 'X-Diskmap-Token': token, 'X-Diskmap-Gen': S.gen },
  });
  if (!r.ok) throw Object.assign(new Error(await r.text()), { code: r.status });
  return r.json();
}
function toast(msg, label, run) {
  const t = $('toast');
  t.replaceChildren(h('span', {}, msg), label ? h('button.link', { onclick: run }, label) : '');
  t.hidden = false;
  clearTimeout(toast.t); toast.t = setTimeout(() => t.hidden = true, label ? 15000 : 8000);
}
/* Jalankan pekerjaan; hasil usang (tab/scan sudah berganti) diabaikan pemanggil. */
async function guard(f) {
  try { return await f(); } catch (e) {
    if (e.code === 409) return refresh();
    if (e.code === 410 && S.dir) { S.dir = 0; return render(); } // folder yang dibuka sudah dihapus
    if (e instanceof TypeError) return; // koneksi putus ditangani oleh live()
    toast(e.message);
  }
}
async function live() {
  for (let miss = 0; miss < 3;) {
    try {
      const r = await fetch('/api/live', { headers: { 'X-Diskmap-Token': token } });
      if (r.status === 403) return stopped('Alamat ini sudah tidak berlaku', await r.text());
      const rd = r.body.getReader();
      miss = 0;
      while (!(await rd.read()).done);
    } catch { /* coba sambung lagi */ }
    miss++;
    await new Promise(r => setTimeout(r, 700));
  }
  stopped('diskmap sudah berhenti', 'Jalankan "diskmap ui" lagi untuk membuka dashboard.');
}
function stopped(title, text) {
  $('tabs').hidden = $('bar').hidden = $('rescan').hidden = true;
  $('drives').replaceChildren();
  main.replaceChildren(h('.center', {}, h('h1', {}, title), h('p.soft', {}, text)));
}

/* ---------- status & scan ---------- */
async function refresh() {
  const s = S.state = await api('state');
  if (s.gen !== S.gen) {
    Object.assign(S, { gen: s.gen, dir: 0, over: null, apps: null, tips: null, dupes: null });
    S.picked.clear(); S.rules.clear();
  }
  drives();
  if (s.job) { scanning(s.job); setTimeout(() => guard(refresh), 350); return; }
  if (s.error) toast(s.error);
  if (s.gen && !S.over) S.over = await api('overview').catch(e => { if (e.code !== 409) throw e; return null; });
  drives();
  render();
}
function drives() {
  const root = (S.state.job?.root || S.over?.root || '').toLowerCase();
  $('drives').replaceChildren(...S.state.volumes.map(v => {
    const used = 1 - v.free / v.total, tight = used >= .9;
    return h('button.drive', { title: root.startsWith(v.root.toLowerCase()) ? 'Sedang ditampilkan' : `Klik untuk memindai ${v.root.slice(0, 2)}`, disabled: !!S.state.job,
      'aria-current': root.startsWith(v.root.toLowerCase()), onclick: () => S.over && root.startsWith(v.root.toLowerCase()) ? visit('map', 0) : scan(v.root) },
      h('span', {}, h('b', {}, v.root.slice(0, 2)), h('span.num', {}, (tight ? 'Hampir penuh, sisa ' : 'Sisa ') + size(v.free))),
      meter(used, tight));
  }));
  $('rescan').hidden = !S.over || !!S.state.job;
}
function meter(part, full) {
  const i = h('i'); i.style.width = Math.min(100, part * 100) + '%';
  return h('span.meter' + (full ? '.full' : ''), {}, i);
}
const scan = root => S.busy || guard(async () => { await api('scan', root); await refresh(); });
$('rescan').onclick = () => scan(S.over.root);

function scanning(j) {
  $('tabs').hidden = true; $('bar').hidden = true;
  const v = S.state.volumes.find(v => v.root.toLowerCase() === j.root.toLowerCase());
  const part = v && Math.min(99, Math.round(j.bytes / (v.total - v.free) * 100));
  const m = v && meter(part / 100);
  if (m) m.style.width = 'min(420px, 80vw)';
  main.replaceChildren(h('.center', {}, h('h1', {}, 'Memindai ' + j.root), h('div.num', {}, v ? part + '%' : nf.format(j.files)), m,
    h('p.soft', {}, `${nf.format(j.files)} file, ${size(j.bytes)}, ${Math.round(j.secs)} detik. Drive berisi jutaan file bisa butuh satu menit.`),
    h('button.quiet', { onclick: () => guard(() => api('cancel', '')) }, 'Batalkan')));
}

/* ---------- kerangka ---------- */
for (const b of $('tabs').children) b.onclick = () => go(b.dataset.tab);
/* Tiap perpindahan masuk riwayat, jadi tombol Back (termasuk di mouse) bekerja. */
const mark = how => history[how]({ tab: S.tab, dir: S.dir, gen: S.gen }, '');
function visit(tab, dir) {
  if (tab === S.tab && dir === S.dir) return;
  mark('replaceState'); S.tab = tab; S.dir = dir; mark('pushState');
  render(); scrollTo(0, 0);
}
const go = tab => visit(tab, S.dir);
addEventListener('popstate', e => {
  if (!e.state || e.state.gen !== S.gen || !S.over || S.busy) return;
  $('ask').close(); S.tab = e.state.tab; S.dir = e.state.dir; render();
});
addEventListener('keydown', e => {
  const f = main.querySelector('input[type=search]');
  if (e.key === '/' && f && !/INPUT|SELECT/.test(document.activeElement.tagName)) { e.preventDefault(); f.focus(); }
});
function render() {
  $('tip').hidden = true;
  bar();
  if (!S.over) {
    $('tabs').hidden = true;
    main.replaceChildren(h('.center', {}, h('h1', {}, 'Drive mana yang mau dilegakan?'),
      h('p.soft', {}, 'Memindai hanya membaca. Tidak ada yang dihapus sebelum kamu menyetujuinya.'),
      h('.filters', {}, S.state.volumes.map(v => h('button', { onclick: () => scan(v.root) }, `Pindai ${v.root.slice(0, 2)} (sisa ${size(v.free)})`)))));
    return;
  }
  $('tabs').hidden = false;
  for (const b of $('tabs').children) b.setAttribute('aria-current', b.dataset.tab === S.tab ? 'page' : 'false');
  ({ map: viewMap, files: viewFiles, apps: viewApps, tips: viewTips })[S.tab]();
}
/* Isi `box` setelah data datang, kecuali pengguna sudah pindah. */
async function fill(box, text, load, draw) {
  box.replaceChildren(h('p.soft', {}, text));
  await guard(async () => { const d = await load(); if (box.isConnected) draw(d); });
}

/* ---------- pilihan & hapus ---------- */
function pick(it) {
  if (it.lock) return h('input', { type: 'checkbox', disabled: true, title: 'Dilindungi: ' + it.lock, 'aria-label': `${it.name} dilindungi: ${it.lock}` });
  return h('input', { type: 'checkbox', checked: S.picked.has(it.id), 'aria-label': 'Pilih ' + it.name,
    onchange: e => { e.target.checked ? S.picked.set(it.id, it) : S.picked.delete(it.id); bar(); } });
}
function bar() {
  const b = $('bar'), v = [...S.picked.values()];
  b.hidden = !v.length;
  if (!v.length) return;
  b.replaceChildren(h('span', {}, `${nf.format(v.length)} item dipilih, ${size(sum(v))}`),
    h('button.quiet', { onclick: () => { S.picked.clear(); render(); } }, 'Batalkan pilihan'),
    h('button.danger', { disabled: S.busy, onclick: () => trash(v) }, 'Pindahkan ke Recycle Bin'));
}
/* Aman, tapi ada harganya (unduh ulang / butuh admin): tidak dicentang otomatis. */
const OPTIONAL = ['paket', 'update'];
const total = tips => tips.reduce((a, t) => a + t.bytes, 0);
const sum = v => v.reduce((a, x) => a + x.size, 0);
const trash = v => act('Pindahkan ke Recycle Bin?', 'Ruang disk baru lega setelah Recycle Bin dikosongkan.', v, 'Pindahkan ke Recycle Bin',
  'trash', v.map(x => x.id).join('\n'), 'dipindahkan ke Recycle Bin');

function act(title, text, items, verb, path, body, done) {
  const d = $('ask');
  const ok = h('button.danger', { onclick: async () => {
    S.busy = true;
    const before = S.state.volumes;
    ok.disabled = no.disabled = true; ok.textContent = 'Sedang dikerjakan...';
    d.oncancel = e => e.preventDefault();
    await guard(async () => {
      const r = await api(path, body);
      const now = (await api('state')).volumes.filter(v => before.some(b => b.root === v.root && v.free - b.free > 1e6));
      toast((r.count ? `${size(r.bytes)} dari ${nf.format(r.count)} item ${done}.` : 'Tidak ada yang dihapus.') +
        now.map(v => ` ${v.root.slice(0, 2)} sekarang sisa ${size(v.free)}.`).join('') +
        (r.failed ? ` ${nf.format(r.failed)} dilewati${r.errors.length ? ': ' + r.errors[0] : ' karena sedang dipakai atau butuh admin'}.` : ''),
        path === 'trash' && r.count && 'Buka Recycle Bin', () => guard(() => api('open-bin', '')));
    });
    S.busy = false; d.oncancel = null; d.close();
    S.picked.clear(); S.rules.clear(); S.over = S.tips = S.dupes = S.apps = null;
    guard(refresh);
  } }, verb);
  const no = h('button.quiet', { onclick: () => d.close() }, 'Batal');
  d.className = '';
  d.replaceChildren(h('h2', {}, title), h('p.soft', {}, text),
    h('ul', {}, items.slice(0, 50).map(x => h('li', {}, h('span', {}, full(x)), h('span.num', {}, size(x.size)))),
      items.length > 50 && h('li', {}, `dan ${nf.format(items.length - 50)} lainnya`)),
    h('p', {}, h('b', {}, `Total ${size(sum(items))}`)), h('.acts', {}, no, ok));
  d.showModal(); no.focus();
}
/* Satu tempat untuk semua tindakan atas satu item. */
function info(it) {
  const d = $('ask'), run = f => () => { d.close(); f(); };
  d.className = 'info';
  const row = (k, v) => v && [h('dt', {}, k), h('dd', {}, v)];
  d.replaceChildren(h('h2', {}, it.name), h('dl', {}, row('Ukuran', size(it.size)), row('Isi', it.dir && nf.format(it.files) + ' file'),
    row('Terakhir diubah', date(it.mtime)), row('Lokasi', it.path ?? it.at), row('Dilindungi', it.lock && it.lock + '. Tidak bisa dihapus dari sini.')),
    h('.acts', {}, h('button.quiet', { onclick: () => d.close() }, 'Tutup'), h('button.quiet', { onclick: run(() => reveal(it.id)) }, 'Buka lokasi'),
      !it.lock && h('button.danger', { onclick: run(() => trash([it])) }, 'Pindahkan ke Recycle Bin')));
  d.showModal();
}
const reveal = id => guard(() => api('reveal', String(id)));

/* ---------- peta disk ---------- */
function viewMap() {
  const o = S.over, v = S.state.volumes.find(v => o.root.toLowerCase().startsWith(v.root.toLowerCase()));
  const next = h('div', {}, h('p.soft', {}, 'Menghitung yang bisa dibersihkan...'));
  const box = h('div', {}), list = h('div', {});
  main.replaceChildren(
    h('h1', {}, v ? `${v.root.slice(0, 2)} tersisa ${size(v.free)} dari ${size(v.total)}` : `${o.root} berisi ${size(o.size)}`),
    next, box,
    h('.cols', {}, list, h('.side', {},
      h('section', {}, h('h2', {}, 'Jenis file'), bars(o.kinds.map(k => ({ ...k, go: () => { S.files = { ...S.files, q: '', kind: k.name, min: '0', older: '0' }; go('files'); } })))),
      h('section', {}, h('h2', {}, 'Terakhir diubah'), bars(['Bulan ini', '1–6 bulan', '6–12 bulan', '1–2 tahun', 'Di atas 2 tahun'].map((name, i) => ({ name, size: o.ages[i] })))),
      h('section', {}, h('h2', {}, 'Folder paling boros'), h('table', {}, h('tbody', {}, o.hot.map(x => h('tr', {},
        h('td.name', {}, h('button.link', { title: full(x), onclick: () => visit('map', x.id) }, x.name), h('small', {}, x.path)), h('td.r.num', {}, size(x.size))))))))));
  tipsData().then(t => {
    const col = (level, title, text, verb) => {
      const v = t.filter(x => x.level === level), n = total(v.filter(x => !OPTIONAL.includes(x.arg))), more = total(v) - n;
      return h('div', {}, h('span.big.num', {}, n ? size(n) : 'Tidak ada'), h('h3', {}, title), h('p.soft', {}, text, more > 0 && ` Ada ${size(more)} cache lain yang bisa ditambahkan.`),
        n + more > 0 && h(level === 'safe' ? 'button' : 'button.quiet', { onclick: () => { viewTips.jump = level; go('tips'); } }, verb));
    };
    next.replaceChildren(h('.next', {}, col('safe', 'Aman dibersihkan', 'Cache dan file sementara di Windows. Dibuat ulang otomatis.', 'Bersihkan'),
      col('review', 'Periksa dulu', 'Recycle Bin, installer lama, dan file besar yang lama tidak diubah.', 'Periksa'),
      col('manual', 'Lewat aplikasinya', 'Milik aplikasi atau Windows. diskmap menunjukkan caranya.', 'Lihat caranya')),
      o.unreadable > 0 && h('p.hint', {}, `${nf.format(o.unreadable)} folder tidak terbaca. Jalankan diskmap sebagai admin untuk hasil penuh.`) || '');
  }).catch(e => next.replaceChildren(h('p.soft', {}, 'Saran gagal dimuat: ' + e.message)));
  folder(box, list);
}
function bars(rows) {
  const max = Math.max(1, ...rows.map(r => r.size));
  return h('.bars', {}, rows.map(r => {
    const i = h('i'); i.style.width = r.size / max * 100 + '%';
    const kids = [h('span', {}, r.name), h('span', {}, i), h('span.num', {}, size(r.size))];
    return r.go ? h('button.barrow', { onclick: r.go, title: `Lihat ${nf.format(r.files)} file` }, kids) : h('.barrow', {}, kids);
  }));
}
function folder(box, list) {
  guard(async () => {
    const d = await api('dir?id=' + S.dir);
    if (!box.isConnected) return;
    const open = id => { mark('replaceState'); S.dir = id; mark('pushState'); folder(box, list); };
    const at = d.crumbs.map(c => c.name.replace(/\\$/, '')).join('\\'), up = d.crumbs.at(-2);
    d.items.forEach(x => x.at = at);
    const map = h('.map', {});
    box.replaceChildren(h('.maphead', {},
      h('.crumbs', {}, up && h('button.quiet', { onclick: () => open(up.id) }, 'Naik satu folder'), d.crumbs.map((c, i) => [i > 0 && h('span.soft', {}, '›'), h('button.link', { onclick: () => open(c.id) }, c.name)]), h('span.soft.num', {}, size(d.size))),
      h('.ramp', {}, 'Baru diubah', h('i', {}, [0, 1, 2, 3, 4].map(i => h('b.c' + i))), 'Lama tidak diubah')),
      h('p.hint', {}, 'Kotak besar yang menyala layak diperiksa: ukurannya besar dan lebih dari 6 bulan tidak diubah. Klik untuk membukanya.'), map);
    new ResizeObserver(() => draw(map, d, open)).observe(map);
    list.replaceChildren(h('h2', {}, 'Isi folder ini'), table(d.items, { open }),
      d.total > d.items.length && h('p.soft', {}, `${nf.format(d.total - d.items.length)} item yang lebih kecil tidak ditampilkan. Cari lewat Semua file.`));
  });
}
/* Treemap squarified: tiap baris diisi selama bentuk kotaknya makin mendekati persegi. */
function squarify(items, x, y, w, ht) {
  const out = [], total = sum(items), k = total ? w * ht / total : 0;
  let i = 0;
  while (i < items.length && w > 0 && ht > 0) {
    const side = Math.min(w, ht);
    let area = 0, worst = Infinity, j = i;
    for (; j < items.length; j++) {
      const a = area + items[j].size * k, t = a / side;
      const r = Math.max(items[i].size * k / t / t, t * t / Math.max(items[j].size * k, 1e-9));
      if (r > worst) break;
      worst = r; area = a;
    }
    const t = area / side;
    let p = 0;
    for (; i < j; i++) {
      const len = items[i].size * k / t;
      out.push(w >= ht ? [items[i], x, y + p, t, len] : [items[i], x + p, y, len, t]);
      p += len;
    }
    if (w >= ht) { x += t; w -= t; } else { y += t; ht -= t; }
  }
  return out;
}
function place(e, x, y, w, ht) { Object.assign(e.style, { left: x + 'px', top: y + 'px', width: Math.max(0, w - 2) + 'px', height: Math.max(0, ht - 2) + 'px' }); }
function draw(map, d, open) {
  const W = map.clientWidth, H = map.clientHeight, items = d.items.filter(x => x.size > 0);
  if (!items.length) { map.replaceChildren(h('p.soft', {}, 'Folder ini kosong.')); return; }
  const out = [];
  for (const [it, x, y, w, ht] of squarify(items, 0, 0, W + 2, H + 2)) {
    if (w < 4 || ht < 4) continue;
    const e = h(`button.tile.${shade(it.cold)}`, { onclick: () => it.dir && !it.link ? open(it.id) : info(it), 'aria-label': `${it.name}, ${size(it.size)}` });
    e.info = it;
    place(e, x, y, w, ht);
    if (w > 46 && ht > 22) e.append(h('span.cap', {}, `${it.name}  ${w > 130 ? size(it.size) : ''}`));
    if (it.kids?.length && w > 90 && ht > 70) {
      // Sisihkan porsi yang tidak termasuk daftar anak supaya luasnya tetap jujur.
      const rest = it.size - sum(it.kids), kids = rest > 0 ? [...it.kids, { size: rest, rest: true }] : it.kids;
      for (const [k, kx, ky, kw, kh] of squarify(kids.sort((a, b) => b.size - a.size), 3, 25, w - 6, ht - 28)) {
        if (k.rest || kw < 5 || kh < 5) continue;
        const c = h(`span.kid.${shade(k.cold)}`, {}, kw > 44 && kh > 20 ? k.name : '');
        c.info = k;
        place(c, kx, ky, kw, kh);
        e.append(c);
      }
    }
    out.push(e);
  }
  map.replaceChildren(...out);
}
document.addEventListener('pointermove', e => {
  let n = e.target;
  while (n && !n.info) n = n.parentElement;
  const t = $('tip');
  t.hidden = !n;
  if (!n) return;
  const i = n.info;
  t.replaceChildren(h('b', {}, i.name), h('br'), `${size(i.size)}${i.dir ? `, ${nf.format(i.files)} file` : ''}`, h('br'),
    i.cold ? `${i.cold}% tidak diubah lebih dari 6 bulan` : `Terakhir diubah ${date(i.mtime)}`);
  t.style.left = Math.min(e.clientX + 14, innerWidth - t.offsetWidth - 8) + 'px';
  t.style.top = (e.clientY + 18 + t.offsetHeight > innerHeight ? e.clientY - t.offsetHeight - 10 : e.clientY + 18) + 'px';
});

/* ---------- tabel file ---------- */
function table(items, o = {}) {
  const row = x => h('tr', {}, h('td.pick', {}, pick(x)),
    h('td.name', { title: full(x) },
      h('button.link', { onclick: () => x.dir && !x.link && o.open ? o.open(x.id) : info(x) }, x.name), x.lock && h('span.lock', { title: x.lock }, '  Dilindungi'), x.link ? ' (link)' : x.cloud ? ' (cloud)' : '',
      x.path != null && h('small', {}, x.path)),
    h('td.r.num.wide', {}, x.dir && !x.link ? nf.format(x.files) + ' file' : ''), h('td.num.wide', {}, date(x.mtime)), h('td.r.num', {}, size(x.size)),
    h('td', {}, h('button.link', { onclick: () => reveal(x.id), 'aria-label': 'Buka lokasi ' + x.name }, 'Buka lokasi')));
  const body = h('tbody', {}, items.map(row));
  const all = h('input', { type: 'checkbox', title: 'Pilih semua yang tampil', 'aria-label': 'Pilih semua yang tampil', onchange: () => {
    for (const c of body.querySelectorAll('.pick input:not(:disabled)')) if (c.checked !== all.checked) c.click();
  } });
  const head = (cls, text, asc, desc) => {
    const on = o.sort && (o.sort === asc ? 'ascending' : o.sort === desc && 'descending');
    return h('th' + cls, on ? { 'aria-sort': on } : {}, o.sort ? h('button', { title: 'Urutkan', onclick: () => o.setSort(o.sort === desc && asc ? asc : desc || asc) },
      text + (on ? on === 'ascending' ? ' ▲' : ' ▼' : '')) : text);
  };
  const t = h('.scroll', {}, h('table', {}, h('thead', {}, h('tr', {}, h('th.pick', {}, all), head('', 'Nama', 'name'), h('th.wide', {}), head('.wide', 'Diubah', 'old', 'new'), head('.r', 'Ukuran', null, 'size'), h('th', {}))), body));
  t.add = v => body.append(...v.map(row));
  return t;
}
function select(label, value, opts, set) {
  return h('select', { 'aria-label': label, onchange: e => set(e.target.value) }, opts.map(([v, t]) => h('option', { value: v, selected: v === value }, t)));
}
function viewFiles() {
  const f = S.files, box = h('div', {});
  let t;
  const load = () => {
    const mine = load.n = (load.n || 0) + 1;
    const q = off => api('files?' + new URLSearchParams({ ...f, offset: off }));
    fill(box, 'Mencari...', () => q(0), d => {
      if (mine !== load.n) return;
      if (!d.total) return box.replaceChildren(h('p', {}, 'Tidak ada file yang cocok.'), h('button.quiet.more', { onclick: () => { S.files = { q: '', kind: '', min: '0', older: '0', sort: f.sort }; render(); } }, 'Hapus semua filter'));
      const tb = table(d.items, opt()), more = h('button.quiet.more', { onclick: () => guard(async () => {
        more.disabled = true;
        const n = await q(shown); tb.add(n.items); shown += n.items.length;
        more.disabled = false; label();
      }) });
      let shown = d.items.length;
      const label = () => { more.hidden = shown >= d.total; more.textContent = `Tampilkan 100 lagi (${nf.format(shown)} dari ${nf.format(d.total)})`; };
      label();
      box.replaceChildren(h('p', {}, `${nf.format(d.total)} file, ${size(d.bytes)}`), tb, more);
    });
  };
  const set = k => v => { f[k] = v; load(); };
  const opt = () => ({ sort: f.sort, setSort: set('sort') });
  main.replaceChildren(h('.filters', {},
    h('input', { type: 'search', placeholder: 'Cari nama file, misalnya .apk atau skripsi', 'aria-label': 'Cari nama file', value: f.q, oninput: e => { clearTimeout(t); t = setTimeout(() => set('q')(e.target.value), 250); } }),
    select('Jenis file', f.kind, [['', 'Semua jenis'], ...S.over.kinds.map(k => [k.name, k.name])], set('kind')),
    select('Ukuran minimum', f.min, [['0', 'Semua ukuran'], ['10485760', 'Di atas 10 MB'], ['104857600', 'Di atas 100 MB'], ['1073741824', 'Di atas 1 GB']], set('min')),
    select('Umur', f.older, [['0', 'Semua umur'], ['30', 'Tidak diubah 1 bulan'], ['180', 'Tidak diubah 6 bulan'], ['365', 'Tidak diubah 1 tahun']], set('older'))), box);
  load();
}

/* ---------- aplikasi ---------- */
function appsData() { return S.apps ? Promise.resolve(S.apps) : appsData.p ||= api('apps').then(a => S.apps = a).finally(() => appsData.p = null); }
function viewApps() {
  const box = h('div', {});
  let q = '', sort = 'size';
  const show = () => {
    const twin = a => a.dir && S.apps.find(b => b !== a && b.dir.toLowerCase() === a.dir.toLowerCase());
    const v = S.apps.filter(a => (a.name + ' ' + a.publisher).toLowerCase().includes(q));
    if (sort === 'name') v.sort((a, b) => a.name.localeCompare(b.name));
    box.replaceChildren(h('p', {}, `${nf.format(v.length)} aplikasi`), h('.scroll', {}, h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, 'Aplikasi'), h('th.wide', {}, 'Versi'), h('th.wide', {}, 'Dipasang'), h('th.r', {}, 'Ukuran'), h('th', {}))),
      h('tbody', {}, v.map(a => h('tr', {}, h('td.name', { title: a.dir }, a.name, twin(a) && ` (satu folder dengan ${twin(a).name})`, h('small', {}, [a.store ? 'Microsoft Store' : a.publisher, a.dir].filter(Boolean).join(', '))),
        h('td.num.wide', {}, a.version.slice(0, 18)), h('td.num.wide', {}, /^\d{4}(0[1-9]|1[0-2])[0-3]\d$/.test(a.installed) ? `${a.installed.slice(0, 4)}-${a.installed.slice(4, 6)}-${a.installed.slice(6)}` : ''),
        h('td.r.num', { title: a.estimate && a.size ? 'Perkiraan dari installer, bukan hasil ukur' : '' }, a.size ? (a.estimate ? 'sekitar ' : '') + size(a.size) : 'tidak diketahui'),
        h('td', {}, a.id != null && h('button.link', { onclick: () => visit('map', a.id) }, 'Lihat isi'))))))));
  };
  main.replaceChildren(h('.lead', {}, h('div', {}, h('h2', {}, 'Aplikasi terpasang'),
    h('p.soft', {}, 'Uninstall dilakukan lewat Settings Windows supaya registry dan layanannya ikut bersih. Ukuran belum termasuk data di AppData.')),
    h('button', { onclick: () => guard(() => api('apps-settings', '')) }, 'Uninstall di Settings')),
    h('.filters', {}, h('input', { type: 'search', placeholder: 'Cari aplikasi atau pembuatnya', 'aria-label': 'Cari aplikasi', oninput: e => { q = e.target.value.toLowerCase(); if (S.apps) show(); } }),
      select('Urutkan', sort, [['size', 'Terbesar dulu'], ['name', 'Nama A–Z']], v => { sort = v; if (S.apps) show(); })), box);
  fill(box, 'Mengukur aplikasi...', appsData, show);
}

/* ---------- saran ---------- */
function tipsData() { return S.tips ? Promise.resolve(S.tips) : tipsData.p ||= api('tips').then(t => S.tips = t).finally(() => tipsData.p = null); }

function viewTips() {
  const box = h('div', {});
  main.replaceChildren(box);
  fill(box, 'Menghitung yang bisa dibersihkan...', tipsData, tips => {
    if (!viewTips.seen || viewTips.seen !== tips) { // default: semua yang aman tercentang
      viewTips.seen = tips;
      S.rules = new Set(tips.filter(t => t.level === 'safe' && !OPTIONAL.includes(t.arg)).map(t => t.arg));
    }
    const of = l => tips.filter(t => t.level === l);
    const go = h('button.danger', { onclick: () => {
      const v = of('safe').filter(t => S.rules.has(t.arg));
      act('Hapus cache dan file sementara?', 'Dihapus permanen, tidak lewat Recycle Bin. Aplikasinya akan membuat ulang yang diperlukan.',
        v.map(t => ({ name: t.title, size: t.bytes })), 'Hapus permanen', 'clean', v.map(t => t.arg).join('\n'), 'dihapus');
    } });
    const label = () => { const v = of('safe').filter(t => S.rules.has(t.arg)); go.textContent = `Bersihkan ${size(sum(v.map(t => ({ size: t.bytes }))))}`; go.disabled = !v.length; };
    label();
    const sec = (id, title, text, rows, btn) => rows.length > 0 && h('section', { id }, h('.sechead', {}, h('div', {}, h('h2', {}, title), h('p.soft', {}, text)), btn), h('.tips', {}, rows));
    main.replaceChildren(
      sec('safe', 'Aman dibersihkan', 'Dibuat ulang otomatis oleh Windows atau aplikasinya.', of('safe').map(t => tipRow(t, h('input', { type: 'checkbox', checked: S.rules.has(t.arg), 'aria-label': t.title,
        onchange: e => { e.target.checked ? S.rules.add(t.arg) : S.rules.delete(t.arg); label(); } }))), go) || h('p', {}, 'Tidak ada cache atau file sementara yang perlu dibersihkan.'),
      sec('review', 'Periksa dulu', 'Mungkin masih kamu perlukan. Buka daftarnya dan pilih sendiri.', of('review').map(t => tipRow(t))) || '',
      sec('manual', 'Lewat aplikasinya', 'diskmap tidak menyentuh ini karena menghapus langsung bisa merusak datanya.', of('manual').map(t => tipRow(t))) || '',
      dupes());
    if (viewTips.jump) $(viewTips.jump)?.scrollIntoView();
    viewTips.jump = null;
  });
}
function tipRow(t, box) {
  let btn = null, items = null;
  if (t.arg === 'bin') btn = h('button.quiet', { onclick: () => act('Kosongkan Recycle Bin?', t.why, [{ name: `${nf.format(t.count)} item di semua drive`, size: t.bytes }], 'Hapus permanen', 'clean', 'bin', 'dihapus') }, 'Kosongkan');
  if (t.action === 'dev') btn = h('button.quiet', { onclick: () => act('Hapus dependensi dan hasil build ini?', t.why, t.items, 'Hapus permanen', 'dev', t.items.map(x => x.id).join('\n'), 'dihapus') }, 'Hapus semua');
  if (t.action === 'command') btn = h('button.quiet', { onclick: () => navigator.clipboard.writeText(t.arg).then(() => toast('Perintah disalin.'), () => toast('Gagal menyalin; salin manual dari layar.')) }, 'Salin perintah');
  if (t.items.length) items = h('details.items', {}, h('summary', {}, `Lihat ${nf.format(t.items.length)} item`),
    t.action === 'trash' ? table(t.items) : h('.scroll', {}, h('table', {}, h('tbody', {}, t.items.map(x => h('tr', {}, h('td.name', { title: x.path }, x.name, h('small', {}, x.path)), h('td.r.num', {}, size(x.size)),
      h('td', {}, h('button.link', { onclick: () => reveal(x.id) }, 'Buka lokasi'))))))));
  return h('.tiprow', {}, box || h('span'), h('span.size.num', {}, size(t.bytes)),
    h('div', {}, h('h3', {}, t.title), h('p.soft', {}, t.why), t.action === 'command' && h('p', {}, h('code', {}, t.arg))), btn || h('span'), items);
}
function dupes() {
  const box = h('div', {});
  const show = d => {
    if (!d.total) return box.replaceChildren(h('p', {}, 'Tidak ada file kembar di atas 10 MB.'));
    box.replaceChildren(h('p', {}, `${nf.format(d.total)} kelompok, ${size(d.waste)} bisa dihemat. Centang salinan yang mau dibuang; sisakan satu di tiap kelompok.`),
      ...d.groups.map(g => h('.tiprow', {}, h('span'), h('span.size.num', {}, size(g.len)), h('div', {}, h('table', {}, h('tbody', {}, g.files.map(x => {
        const c = pick(x);
        c.addEventListener('change', () => {
          if (g.files.every(y => S.picked.has(y.id))) { S.picked.delete(x.id); c.checked = false; bar(); toast('Sisakan minimal satu salinan.'); }
        });
        return h('tr', {}, h('td.pick', {}, c), h('td.name', { title: x.path }, x.name, h('small', {}, x.path)), h('td.num.wide', {}, date(x.mtime)), h('td', {}, h('button.link', { onclick: () => reveal(x.id) }, 'Buka lokasi')));
      })))), h('span'))));
  };
  const b = h('button.quiet', { onclick: () => { b.disabled = true; fill(box, 'Membandingkan isi file. Di drive besar bisa beberapa menit...', async () => S.dupes = await api('dupes?min=10485760'), show).finally(() => b.disabled = false); } }, 'Cari file kembar');
  if (S.dupes) show(S.dupes);
  return h('section', {}, h('.sechead', {}, h('div', {}, h('h2', {}, 'File kembar'), h('p.soft', {}, 'Mencari file di atas 10 MB yang isinya sama persis di folder yang dipindai.')), b), box);
}

live();
guard(refresh);
