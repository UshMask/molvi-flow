'use strict';
const $ = selector => document.querySelector(selector);
const reduced = matchMedia('(prefers-reduced-motion: reduce)');
const modes = [...document.querySelectorAll('.modes button')];
const steps = [...document.querySelectorAll('li button')];
const demos = [
  ['Встреча в пятницу в десять утра.', 'Пример без микрофона. Попробуйте переключить режим.'],
  ['Отправь отчёт в Telegram до обеда.', 'Исходная фраза «Ну типа отправь отчёт в телеграм до обеда».'],
  ['The meeting is on Friday at ten.', 'Перевод с русского на английский. В приложении нужна модель перевода.']
];
let choice = 0, timer;
function show(buttons, selected) {
  buttons.forEach((button, i) => button.setAttribute('aria-pressed', String(i === selected)));
}
function play(i) {
  clearInterval(timer);
  choice = i;
  show(modes, i);
  const [sentence, hint] = demos[i];
  $('#explain').textContent = hint;
  const phrase = $('#phrase');
  if (reduced.matches) { phrase.textContent = sentence; return; }
  let n = 0;
  phrase.textContent = '';
  timer = setInterval(() => {
    phrase.textContent = sentence.slice(0, ++n);
    if (n >= sentence.length) clearInterval(timer);
  }, 43);
}
modes.forEach((btn, i) => btn.onclick = () => play(i));
$('#play').onclick = () => play(choice);
steps.forEach((btn, i) => btn.onclick = () => {
  show(steps, i);
  $('#shot').src = 'media/' + ['quick-mic','examples','quick-success'][i] + '.png';
  $('#shot').alt = btn.textContent;
  $('figcaption').textContent = btn.textContent;
});
const canvas = $('canvas'), ctx = canvas.getContext('2d');
const draft = $('.draft');
let width, height, previous = -100, raf, visible = false;
function resize() {
  const scale = Math.min(window.devicePixelRatio || 1, 2);
  width = canvas.clientWidth;
  height = canvas.clientHeight;
  canvas.width = width * scale;
  canvas.height = height * scale;
  ctx.setTransform(scale, 0, 0, scale, 0, 0);
  render(0);
}
function render(t) {
  ctx.clearRect(0, 0, width, height);
  const y = height * .54;
  const glow = ctx.createRadialGradient(width/2, y, 0, width/2, y, width*.49);
  glow.addColorStop(0, '#2eb7a636');
  glow.addColorStop(.68, '#20678118');
  glow.addColorStop(1, '#11243500');
  ctx.save();
  ctx.translate(0,y);
  ctx.scale(1, height / width);
  ctx.translate(0,-y);
  ctx.fillStyle = glow;
  ctx.fillRect(0, y-width, width, 2*width);
  ctx.restore();
  draft.style.setProperty('--pulse',.72+.26*Math.cos(t*3));
  const spacing = width < 600 ? 5 : 7;
  ctx.lineWidth = width < 600 ? 2 : 2.8;
  ctx.lineCap = 'round';
  for(let n=0; n*spacing < width/2; n++) {
    const x = n*spacing, p = 2*x/width;
    const a = Math.sin(p*15-t*.9) * Math.sin(p*10+t*.54);
    const b = (.46+.54*Math.pow(Math.sin(n*2.39+t*1.6),2));
    const env = Math.pow(1-p,.74);
    const fade = Math.max(0, Math.min(1, (x - Math.min(width * .29, 110)) / 65));
    const size = 1+height*.45*env*(.2+.8*Math.abs(a))*b*fade;
    ctx.strokeStyle = 'rgba('+Math.round(99-42*p)+', '+Math.round(244-58*p)+', 222,' + (.02+env*.89*fade) + ')';
    for (const sign of [-1,1]) {
      ctx.beginPath();
      ctx.moveTo(width/2+x*sign, y-size);
      ctx.lineTo(width/2+x*sign, y+size);
      ctx.stroke();
    }
  }
}
function tick(time) {
  if (time - previous >= 40) { previous = time; render(time/1000); }
  raf = requestAnimationFrame(tick);
}
function toggle() {
  cancelAnimationFrame(raf);
  if (!visible || document.hidden) return;
  if (reduced.matches) render(0);
  else raf = requestAnimationFrame(tick);
}
new IntersectionObserver(([entry]) => { visible = entry.isIntersecting; toggle(); }).observe(canvas);
document.addEventListener('visibilitychange', toggle);
reduced.addEventListener('change', () => { toggle(); play(choice); });
new ResizeObserver(resize).observe(canvas);
resize();
play(0);
