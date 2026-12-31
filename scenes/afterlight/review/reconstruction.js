"use strict";
const $ = id => document.getElementById(id);
const {modes, keys, fps} = JSON.parse($("data").textContent);
const panels = ["A", "B"];
const videos = panels.map(id => $("video" + id));
const [a, b] = videos;
const last = keys.at(-1);
$("timeline").max = last;
if (!Object.values(modes).every(mode => "ms" in mode)) $("reference").remove();
let frame = 0;
let playing = false;
let still = true;
let revision = 0;
const marks = [];

function indicate(value) {
  frame = Math.max(0, Math.min(last, value));
  $("timeline").value = frame;
  $("frames").textContent = String(frame).padStart(3, "0") + " / " + last;
  $("kind").textContent = still ? "PNG · 无损图" : "MP4 · 录像";
  marks.forEach((btn, i) => btn.setAttribute("aria-pressed", still && frame === keys[i]));
}

function align() {
  // Seek to the middle of the requested frame, away from rounding boundaries.
  for (const v of videos) {
    if (v.readyState >= 1) v.currentTime = (frame + 0.5) / fps;
  }
}

function show(value, original = false) {
  ++revision;
  playing = false;
  still = original;
  $("play").textContent = "播放";
  $("note").textContent = "";
  indicate(value);
  for (const id of panels) {
    const video = $("video" + id);
    video.pause();
    const img = $("still" + id);
    if (still) {
      img.src = $(id.toLowerCase()).value + "/shot_" + String(frame).padStart(4, "0") + ".png";
    }
    img.hidden = !still;
    video.hidden = still;
  }
  if (!still) align();
}

function update(token) {
  if (!playing || token !== revision) return;
  if (a.ended || b.ended) return show(last);
  indicate(Math.floor(a.currentTime * fps));
  // Independent video decoders can drift. Seeking and pausing always
  // re-align both streams to one common frame index.
  const drift = b.currentTime - a.currentTime;
  if (Math.abs(drift) > 1 / fps && !b.seeking) b.currentTime = a.currentTime;
  requestAnimationFrame(() => update(token));
}

async function toggle() {
  if (playing) return show(frame);
  show(frame === last ? 0 : frame);
  const token = revision;
  playing = true;
  $("play").textContent = "暂停";
  try {
    await Promise.all(videos.map(v => v.play()));
    update(token);
  } catch {
    if (token !== revision) return;
    show(frame);
    $("note").textContent = "无法播放。请确认浏览器支持 H.264，或点选无损帧。";
  }
}

function choose(id) {
  const choice = $(id.toLowerCase()).value;
  const item = modes[choice];
  const video = $("video" + id);
  if (video.getAttribute("src") !== choice + ".mp4") video.src = choice + ".mp4";
  $(id === "A" ? "leftName" : "rightName").textContent = item.label;
  $("size" + id).textContent = item.input.replace("x", "×");
  $("flags" + id).textContent = item.flags;
  if ($("reference")) {
    $("ms" + id).textContent = item.ms;
    $("count" + id).textContent = item.severe;
  }
}

for (const id of panels) {
  const select = $(id.toLowerCase());
  for (const [name, {label}] of Object.entries(modes)) {
    select.add(new Option(label, name));
  }
  select.onchange = () => {
    choose(id);
    show(frame, still);
  };
  $("video" + id).onloadedmetadata = () => {
    if (!playing) align();
  };
}

for (const key of keys) {
  const button = document.createElement("button");
  button.textContent = String(key).padStart(3, "0");
  button.onclick = () => show(key, true);
  $("kind").before(button);
  marks.push(button);
}

function zoom(on, anchor = "50% 50%") {
  $("zoom").setAttribute("aria-pressed", on);
  $("comparison").style.setProperty("--zoom", on ? 2 : 1);
  $("comparison").style.setProperty("--anchor", anchor);
}

$("zoom").onclick = () => zoom($("zoom").getAttribute("aria-pressed") !== "true");
$("slider").ondblclick = e => {
  const box = $("slider").getBoundingClientRect();
  const x = 100 * (e.clientX - box.left) / box.width;
  const y = 100 * (e.clientY - box.top) / box.height;
  zoom($("zoom").getAttribute("aria-pressed") !== "true", x + "% " + y + "%");
};
$("slider").oninput = () => $("comparison").style.setProperty("--pos", $("slider").value + "%");
$("timeline").oninput = () => show($("timeline").valueAsNumber);
$("play").onclick = toggle;
$("prev").onclick = () => show(frame - 1);
$("next").onclick = () => show(frame + 1);
$("reset").onclick = () => {
  $("a").value = "taa";
  $("b").value = "rr";
  panels.forEach(choose);
  $("slider").value = 50;
  $("slider").oninput();
  zoom(false);
  show(0, true);
};
$("reset").click();
