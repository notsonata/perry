// Uses a camera in a browser as a website would, without showing the browser and with an empty
// profile, and tells what it got.
//
//   node scripts/windows/check-camera.mjs <browser.exe> <part of the camera's name> [picture.png] [width] [height]
//
// Chrome and Edge. Nothing leaves the PC: the page comes from 127.0.0.1.

import { spawn } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";

const [browser, wanted, file, width = "1280", height = "720"] = process.argv.slice(2);
if (!browser || !wanted) {
  console.error("usage: check-camera.mjs <browser.exe> <camera> [picture.png] [width] [height]");
  process.exit(2);
}

async function page(wanted, width, height) {
  const result = {};
  try {
    // the names are only told once a camera may be used
    (await navigator.mediaDevices.getUserMedia({ video: true })).getTracks().forEach((t) => t.stop());
    const devices = await navigator.mediaDevices.enumerateDevices();
    const cameras = devices.filter((d) => d.kind === "videoinput");
    result.cameras = cameras.map((d) => d.label);
    const camera = cameras.find((d) => d.label.includes(wanted));
    if (!camera) throw new Error("not found");
    const start = performance.now();
    const stream = await navigator.mediaDevices.getUserMedia({
      video: { deviceId: { exact: camera.deviceId }, width, height },
    });
    const video = document.querySelector("video");
    video.srcObject = stream;
    await video.play();
    await new Promise((done) => video.requestVideoFrameCallback(done));
    result.firstPictureAfterMs = Math.round(performance.now() - start);
    result.settings = stream.getVideoTracks()[0].getSettings();
    delete result.settings.deviceId;
    delete result.settings.groupId;
    let count = 0;
    const again = () => { count += 1; video.requestVideoFrameCallback(again); };
    video.requestVideoFrameCallback(again);
    await new Promise((done) => setTimeout(done, 3000));
    result.picturesPerSecond = Math.round(count / 0.3) / 10;
    const canvas = document.createElement("canvas");
    [canvas.width, canvas.height] = [video.videoWidth, video.videoHeight];
    const context = canvas.getContext("2d");
    context.drawImage(video, 0, 0);
    const at = (x, y) => [...context.getImageData(x, y, 1, 1).data].slice(0, 3);
    result.size = [canvas.width, canvas.height];
    result.corner = at(2, 2);
    result.middle = at(canvas.width / 2, canvas.height / 2);
    result.picture = canvas.toDataURL("image/png");
    stream.getTracks().forEach((t) => t.stop());
  } catch (e) {
    result.error = `${e.name}: ${e.message}`;
  }
  await fetch("/result", { method: "POST", body: JSON.stringify(result) });
}

const html = `<!doctype html><video muted></video><script>(${page})(${JSON.stringify(wanted)}, ${Number(width)}, ${Number(height)})</script>`;
const profile = mkdtempSync(join(tmpdir(), "perry-camera-"));
let child;

function end(code) {
  child?.once("exit", () => {
    // the browser may still write for a moment
    try { rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 }); } catch {}
    process.exit(code);
  });
  child?.kill();
  setTimeout(() => process.exit(code), 5000);
}

const server = createServer((request, response) => {
  if (request.method !== "POST") {
    response.setHeader("content-type", "text/html");
    return response.end(html);
  }
  let body = "";
  request.on("data", (data) => (body += data));
  request.on("end", () => {
    response.end();
    const { picture, ...result } = JSON.parse(body);
    console.log(JSON.stringify(result, null, 1));
    if (picture && file) writeFileSync(file, Buffer.from(picture.split(",")[1], "base64"));
    end(result.error ? 1 : 0);
  });
});
server.listen(0, "127.0.0.1", () => {
  child = spawn(browser, [
    "--headless=new",
    "--no-first-run",
    "--mute-audio",
    // answers the question whether the page may use the camera
    "--use-fake-ui-for-media-stream",
    `--user-data-dir=${profile}`,
    `http://127.0.0.1:${server.address().port}/`,
  ], { stdio: "ignore" });
});
setTimeout(() => { console.error("no answer within 40 s"); end(1); }, 40000).unref();
