"use strict";
const $ = (id) => document.getElementById(id);
const data = JSON.parse($("measurements").textContent);
const frames = data.frames.map(values =>
  Object.fromEntries(data.columns.map((name, i) => [name, values[i]])));
const video = $("video");
const last = frames.length - 1;
const fps = 30;
const format = new Intl.NumberFormat("zh-CN").format;
const places = [
  [0, "市场入口"], [9, "汐见食堂"], [21, "市场街区"], [28, "高架列车"],
  [35, "天文观测站"], [43, "天际线"], [60, "龙形天线"], [68, "温室上空"],
  [73, "锦鲤灯"], [81, "月桥"], [86, "水上花园"], [92, "返回市场"],
];
let current = -1;
let loopStart = null;
let view = "tour";
for (const [i, f] of frames.entries()) {
  const prev = frames[Math.max(0, i - 1)];
  f.dl = Math.abs(f.luma - prev.luma);
  f.warning = f.dl > 2.5 || Math.abs(f.dark_pct - prev.dark_pct) > 1.8;
}
function timecode(i) {
  const sec = i / fps;
  return String(Math.floor(sec/60)).padStart(2, "0") + ":" + (sec % 60).toFixed(2).padStart(5, "0");
}
function paint(i) {
  i = Math.max(0, Math.min(last, i));
  if (current === i) return;
  current = i;
  const f = frames[i];
  $("time").textContent = timecode(i);
  $("frames").textContent = `录像 ${i}  /  引擎 ${f.frame}`;
  $("location").textContent = places.filter(([start]) => i >= start * fps).at(-1)[1];
  $("height").textContent = `Y ${f.eye_y.toFixed(1)} m`;
  $("overlap").textContent = format(f.overlap_rows);
  $("changed").textContent = format(f.representation_changes);
  $("simple").textContent = format(f.simplified_changes);
  $("cuts").textContent = f.hlod_switches;
  $("error").textContent = `${f.max_visible_error_px.toFixed(3)} px`;
  $("near").textContent = f.bounds_within_320m;
  $("bad").textContent = `${f.cold_aggregates} / ${f.clipped}`;
  $("luma").textContent = `${f.dl.toFixed(2)} / 255`;
  $("luma").style.color = f.warning ? "var(--rose)" : "";
  $("head").style.left = (100 * i / last) + "%";
  $("scrub").value = i;
  $("scrub").setAttribute("aria-valuetext", `第 ${i} 帧，${timecode(i)}`);
}
function around(index) {
  return Math.min(last + 1 - fps, Math.max(0, index - fps / 2));
}
function seek(index) {
  video.pause();
  const i = Math.max(0, Math.min(last, index));
  if (loopStart !== null) loopStart = around(i);
  // Seek inside a frame. A rounded MP4 timestamp on the boundary can show its predecessor.
  video.currentTime = (i + 0.2) / fps;
  paint(i);
  $("overlay").hidden = true;
}
async function toggle() {
  if (!video.paused) { video.pause(); return; }
  if (current === last) {
    if (loopStart !== null) video.currentTime = loopStart / fps;
    else seek(0);
  }
  try { await video.play(); }
  catch (err) { if (err.name !== "AbortError") $("failure").hidden = false; }
}
video.onerror = () => { $("failure").hidden = false; };
video.onplay = () => { $("play").textContent = "暂停"; $("overlay").hidden = true; };
video.onpause = () => { $("play").textContent = "播放"; };
video.onended = () => {
  if (loopStart === null) { paint(last); return; }
  video.currentTime = loopStart / fps;
  toggle();
};
function present(index) {
  if (loopStart !== null && index >= loopStart + fps) {
    video.currentTime = (loopStart + 0.2) / fps;
    paint(loopStart);
  } else {
    paint(index);
  }
}
if ("requestVideoFrameCallback" in video) {
  video.requestVideoFrameCallback(function tick(_, info) {
    if (!video.paused && !video.seeking) present(Math.round(info.mediaTime * fps));
    video.requestVideoFrameCallback(tick);
  });
} else {
  const tick = () => {
    if (!video.paused && !video.seeking) present(Math.floor(video.currentTime * fps));
    requestAnimationFrame(tick);
  };
  tick();
}
$("scrub").oninput = (e) => seek(Number(e.target.value));
$("speed").onchange = (e) => { video.playbackRate = Number(e.target.value); };
$("play").onclick = $("overlay").onclick = video.onclick = toggle;
$("prev").onclick = () => seek(current - 1);
$("next").onclick = () => seek(current + 1);
$("loop").onclick = () => {
  if (loopStart === null) {
    loopStart = around(current);
    video.currentTime = (loopStart + 0.2) / fps;
    paint(loopStart);
    if (video.paused) toggle();
  } else {
    loopStart = null;
  }
  $("loop").setAttribute("aria-pressed", loopStart !== null);
};
$("jump").onclick = () => {
  const next = frames.findIndex((f, i) => i > current && f.representation_changes > 0);
  const index = next >= 0 ? next : frames.findIndex(f => f.representation_changes > 0);
  if (index >= 0) seek(index);
};
window.addEventListener("keydown", (e) => {
  if (view !== "tour" || e.ctrlKey || e.metaKey || e.altKey || e.target.matches("select")) return;
  if (e.key === " " && !e.target.matches("button")) toggle();
  else if (e.key === "ArrowLeft") seek(current - 1);
  else if (e.key === "ArrowRight") seek(current + 1);
  else return;
  e.preventDefault();
});
function maximum(field) {
  return frames.reduce((peak, f, i) => f[field] > frames[peak][field] ? i : peak, 0);
}
for (const [name, field] of [
  ["交接附加行最多", "overlap_rows"],
  ["表示变化最多", "representation_changes"],
  ["亮度步差最大", "dl"],
]) {
  const i = maximum(field);
  const b = document.createElement("button");
  b.textContent = name;
  b.appendChild(document.createElement("span")).textContent = timecode(i) + "  ↗";
  b.onclick = () => seek(i);
  $("bookmarks").append(b);
}
function draw() {
  const el = $("chart");
  if (!el.clientWidth) return;
  const width = el.width = Math.round(el.clientWidth * devicePixelRatio);
  const h = el.height = Math.round(el.clientHeight * devicePixelRatio);
  const ctx = el.getContext("2d");
  ctx.fillStyle = "#2b3646";
  for (let x = 0; x <= 10; ++x) ctx.fillRect(width * x / 10, 0, 1, h);
  for (const [key, color, base, span] of [
    ["overlap_rows", "#6ce3d2", .58, .50], ["representation_changes", "#ffb26d", 1, .36]
  ]) {
    const peak = Math.max(1, frames[maximum(key)][key]);
    ctx.fillStyle = color;
    frames.forEach((f, i) => {
      if (!f[key]) return;
      const y = Math.max(1, h * span * Math.sqrt(f[key] / peak));
      ctx.fillRect(Math.floor(width * i / frames.length), h * base - y, Math.ceil(width / frames.length), y);
    });
  }
  ctx.fillStyle = "#ff6787";
  frames.forEach((f, i) => {
    if (f.warning) ctx.fillRect(Math.floor(width * i / frames.length), 0, 2 * devicePixelRatio, h);
  });
}
new ResizeObserver(draw).observe($("chart"));
paint(0);
if (video.error) video.onerror();

// Both images share the same lens, simulation time and screen-space coordinates.
function showShot(i) {
  const name = "shot_" + String(i).padStart(2, "0") + ".png";
  $("viewMega").href = $("mega").src = "shadows/mega/" + name;
  $("viewVsm").href = $("vsm").src = "shadows/vsm/" + name;
  [...$("locations").children].forEach((b, n) => b.setAttribute("aria-pressed", n === i));
}
data.shots.forEach(([name], i) => {
  const b = document.createElement("button");
  b.textContent = name;
  b.onclick = () => showShot(i);
  $("locations").append(b);
});
$("slider").oninput = () => {
  const pos = Number($("slider").value);
  $("comparison").style.setProperty("--pos", pos + "%");
  document.querySelector(".label.left").hidden = pos < 18;
  document.querySelector(".label.right").hidden = pos > 90;
};
let enlarged = false;
$("zoom").onclick = () => {
  enlarged = !enlarged;
  $("zoom").setAttribute("aria-pressed", enlarged);
  $("zoom").textContent = enlarged ? "恢复 1×" : "放大 2×";
  $("comparison").style.setProperty("--zoom", enlarged ? "2" : "1");
  $("comparison").style.removeProperty("--anchor");
};
function anchor(e) {
  if (!enlarged) return;
  const {left, top, width, height} = $("comparison").getBoundingClientRect();
  const x = 100 * (e.clientX - left) / width;
  const y = 100 * (e.clientY - top) / height;
  $("comparison").style.setProperty("--anchor", x + "% " + y + "%");
}
$("slider").onpointermove = e => { if (!e.buttons) anchor(e); };
$("slider").onpointerdown = e => { if (e.pointerType === "touch") anchor(e); };
$("reset").onclick = () => { $("slider").value = 50; $("slider").oninput(); };
showShot(1);

function average(rows, key) {
  return rows.reduce((sum, r) => sum + Number(r[key]), 0) / rows.length;
}
function bar(parent, pct) {
  parent.appendChild(document.createElement("span")).style.width = pct + "%";
}
const scale = Math.max(...data.culling.map(r => Number(r.main_submitted_M)));
for (const [name, mode] of [["关闭 Hi-Z","none"], ["开启 Hi-Z", "all"]]) {
  const rows = data.culling.filter(r => r.dag_hiz === mode);
  const line = document.createElement("div");
  line.className = "bar";
  line.appendChild(document.createElement("strong")).textContent = name;
  const track = line.appendChild(document.createElement("div"));
  bar(track, 100 * average(rows,"main_ndag_M") / scale);
  bar(track, 100 * average(rows,"main_indexed_M") / scale);
  line.appendChild(document.createElement("b")).textContent = average(rows,"main_submitted_M").toFixed(3) + " M";
  line.appendChild(document.createElement("b")).textContent = average(rows,"fps").toFixed(2) + " FPS";
  $("bars").append(line);
}
for (const [name,mode,flat] of [
  ["全部启用","all",0], ["仅实例","instance",0], ["仅节点","node",0],
  ["仅簇","cluster",0], ["关闭遮挡","none",0], ["全开，关闭分层","all",1]
]) {
  const runs = data.layers.filter(r => r.dag_hiz === mode && +r.dag_flat === flat);
  const mean = key => average(runs,key);
  const tr = $("layers").insertRow();
  const cells = [name, format(Math.round(mean("nodes"))), format(Math.round(mean("meshlets"))),
    format(Math.round(mean("hw_bricks")+mean("sw_bricks"))), mean("main_submitted_M").toFixed(3) + " M",
    mean("gfx_mean_ms").toFixed(3) + " ms", mean("gfx_p95_ms").toFixed(3) + " ms"];
  cells.forEach(cell => { tr.insertCell().textContent = cell; });
}
for (const tab of document.querySelectorAll("nav button")) {
  tab.onclick = () => {
    view = tab.dataset.go;
    if (view !== "tour") video.pause();
    document.querySelectorAll("main section").forEach(p => { p.hidden = p.id !== view; });
    document.querySelectorAll("nav button").forEach(b => b.setAttribute("aria-pressed", b === tab));
    if (view === "tour") draw();
  };
}
