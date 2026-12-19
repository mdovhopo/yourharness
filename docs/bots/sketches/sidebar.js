// The app's sidebar with a Bots section, shared by the sketches: <div class="side" data-sel="scout|session"></div>
document.addEventListener('DOMContentLoaded', () => {
  const el = document.querySelector('.side[data-sel]'); if (!el) return;
  const sel = el.dataset.sel, s = k => (k === sel ? ' sel' : '');
  const mini = c => `<span class="av ${c}" style="width:14px;height:14px;font-size:8px;border-radius:4px">${c[0].toUpperCase()}</span>`;
  el.innerHTML = `
    <div class="lights"><i style="background:#ff5f57"></i><i style="background:#febc2e"></i><i style="background:#28c840"></i></div>
    <div class="row"><i data-i="edit"></i><span class="t">New Thread</span><span class="k">⌘N</span></div>
    <div class="row"><i data-i="search"></i><span class="t">Search</span><span class="k">⌘K</span></div>
    <div class="row"><i data-i="bolt"></i><span class="t">Automations</span><span class="k">⇧⌘A</span></div>
    <div class="sec"><span>BOTS</span><span data-i="plus"></span></div>
    <div class="row${s('scout')}"><span class="av scout">S</span><span class="t" style="font-weight:600">Scout</span><span class="dot ok"></span></div>
    <div class="row child"><i data-i="inbox" class="ter"></i><span class="t">Main · DMs with Maxim</span><span class="k">2m</span></div>
    <div class="row child${s('session')}"><span class="dot work"></span><span class="t">#eng · checkout test flaky</span><span class="badge">2</span></div>
    <div class="row child"><span class="dot wait"></span><span class="t">#release · 0.9.8 notes</span><span class="k">14m</span></div>
    <div class="row child"><i data-i="clock" class="ter"></i><span class="t sec2">Morning PR sweep</span><span class="k">9:00</span></div>
    <div class="row${s('ledger')}"><span class="av ledger">L</span><span class="t" style="font-weight:600">Ledger</span><span class="dot"></span></div>
    <div class="sec"><span>PROJECTS</span><span></span></div>
    <div class="row"><i data-i="home"></i><span class="t">Home</span></div>
    <div class="row"><i data-i="folder"></i><span class="t">atlas-api</span></div>
    <div class="row child"><span class="dot work"></span><span class="t">Fix flaky checkout</span>${mini('scout')}</div>
    <div class="row child"><span class="dot"></span><span class="t">OpenAPI 3.1 spec for exi…</span><span class="k">1h</span></div>
    <div class="row"><i data-i="folder"></i><span class="t">atlas-web</span></div>
    <div class="row child"><span class="dot ok"></span><span class="t">Repro in browser</span>${mini('scout')}</div>
    <div class="row child"><span class="dot"></span><span class="t">Habit list UX improvements</span><span class="k">2d</span></div>
    <div class="row"><i data-i="folder"></i><span class="t">yourharness</span></div>
    <div style="flex:1"></div><div class="hr" style="margin:8px 0"></div>
    <div class="row cap ter"><span class="t">Claude Max · 5h 31% · 7d 44%</span></div>`;
});
