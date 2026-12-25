// Optional integration test: isolated Chromium profile, generated media, no real
// browser profile or host registration. Set IDMXL_TEST_CHROMIUM to a Chromium/CfT
// executable and IDMXL_PLAYWRIGHT_MODULE to an installed Playwright index.mjs.
import assert from "node:assert/strict";
import fs from "node:fs/promises";
import path from "node:path";
import http from "node:http";
import {fileURLToPath, pathToFileURL} from "node:url";
const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const {chromium} = await import(pathToFileURL(process.env.IDMXL_PLAYWRIGHT_MODULE || path.join(root, ".local/browser-tests/node_modules/playwright/index.mjs")));
const run = path.join(root, ".test-output", `video-browser-${Date.now()}`);
await fs.mkdir(run, {recursive: true});
const extension = path.join(run, "extension");
await fs.cp(path.join(root, "extensions/edge"), extension, {recursive: true});
const manifest = JSON.parse(await fs.readFile(path.join(extension, "manifest.json"), "utf8"));
// Grants belong only to this disposable test extension/profile.
manifest.permissions.push("webRequest");
manifest.optional_permissions = manifest.optional_permissions.filter(p => p !== "webRequest");
manifest.host_permissions = manifest.optional_host_permissions;
await fs.writeFile(path.join(extension, "manifest.json"), JSON.stringify(manifest));
let clip = Buffer.alloc(0);
const server = http.createServer((req, res) => {
  const route = new URL(req.url, "http://localhost").pathname;
  if (route === "/clip.webm") {res.writeHead(200, {"Content-Type":"video/webm", "Content-Length":clip.length});res.end(clip);return;}
  if (route === "/stream") {res.writeHead(200, {"Content-Type":"application/vnd.apple.mpegurl"});res.end('#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100000,RESOLUTION=1920x1080\nclip.m3u8\n');return;}
  res.writeHead(200, {"Content-Type":"text/html"});
  const player='<video width="640" height="360" controls autoplay muted loop src="/clip.webm"></video>';
  res.end(`<!doctype html><title>Original test video</title><style>body{font:16px system-ui;background:#f4f7f3;padding:30px}video{background:#183b30;display:block}</style><h1>Original test video</h1>${route==='/empty'?'No video here':route==='/record'?'<canvas width="320" height="180"></canvas>':route==='/iframe'?'<iframe src="/watch" width="760" height="500"></iframe>':route==='/blob'?'<video width="640" height="360" controls autoplay muted loop></video><script>fetch("/clip.webm").then(r=>r.blob()).then(blob=>{document.querySelector("video").src=URL.createObjectURL(blob);return fetch("/stream?token=fixture-secret")})</script>':player}`);
});
await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
const base = `http://127.0.0.1:${server.address().port}`;
const launch = {headless: true, executablePath: process.env.IDMXL_TEST_CHROMIUM};
let context;
const checks = [], errors = [];
try {
  clip = await fs.readFile(path.join(root, "tests/fixtures/browser-video.webm"));
  assert.ok(clip.length > 1000, "The generated video fixture is missing its frames");
  context = await chromium.launchPersistentContext(path.join(run,"profile"), {...launch,viewport:{width:1100,height:850},ignoreDefaultArgs:["--disable-extensions"],args:[`--disable-extensions-except=${extension}`,`--load-extension=${extension}`]});
  await context.addInitScript(() => {
    if (location.protocol!=="chrome-extension:" || !location.pathname.endsWith("/media.html")) return;
    globalThis.testRequests=[];let enqueues=0;
    chrome.runtime.sendNativeMessage=async(_host,request)=>{
      globalThis.testRequests.push(request);
      if(request.version===5)return {version:5,accepted:true,request_id:request.request_id,jobs:[]};
      if(request.kind==='media_inspect')return {version:8,accepted:true,request_id:request.request_id,inspection:{kind:'hls',choices:[{id:'v720',role:'video',height:720,width:1280,group:'en',label:'1280x720 · original'},{id:'v1080',role:'video',height:1080,width:1920,group:'jp',label:'1920x1080 · original'},{id:'en',role:'audio',group:'en',label:'English'},{id:'jp',role:'audio',group:'jp',label:'Japanese'}]}};
      if(request.kind==='media_enqueue' && ++enqueues===1)return {accepted:false,error:'user_cancelled'};
      return {version:8,accepted:true,request_id:request.request_id,job_id:'fixture-job',activation:{queue_started:true,desktop_requested:true}};
    };
  });
  const worker=context.serviceWorkers()[0] || await context.waitForEvent('serviceworker');
  worker.on('console',m=>{if(m.type()==='error')errors.push(m.text());});
  const extensionId=new URL(worker.url()).host;
  await worker.evaluate(async () => {
    for(let i=0;i<100;i++) {
      if((await chrome.scripting.getRegisteredContentScripts()).some(s=>s.id==='idmxl-video-panel'))return;
      await new Promise(resolve=>setTimeout(resolve,100));
    }
    throw new Error('Video content script did not register');
  });
  const page=await context.newPage();page.on('pageerror',e=>errors.push(e.message));
  page.on('console',m=>{if(m.type()==='error')console.log('Fixture console:',m.text());});
  let downloads=0;page.on('download',()=>downloads++);
  await page.goto(base+'/watch');
  try { await page.waitForFunction(()=>document.querySelector('video').readyState>=2); }
  catch(error) { console.log(await page.evaluate(()=>{const v=document.querySelector('video');return {ready:v.readyState,network:v.networkState,error:v.error?.message,src:v.currentSrc};}));throw error; }
  const panel=page.locator('[data-idmxl-video-panel]');
  try { await panel.waitFor({state:'visible'}); }
  catch(error) {
    console.log('Detector diagnostic:',await worker.evaluate(async()=>({cache:await chrome.storage.session.get('mediaCandidates'),scripts:await chrome.scripting.getRegisteredContentScripts(),tabs:await chrome.tabs.query({})})));
    await page.screenshot({path:path.join(run,'panel-failure.png')});throw error;
  }
  await page.screenshot({path:path.join(run,'video-button.png')});
  checks.push('Direct video detected with visible overlay and successful playback');
  const box=await panel.boundingBox();
  const opened=context.waitForEvent('page');await page.mouse.click(box.x+100,box.y+18);
  const picker=await opened;await picker.waitForLoadState();await picker.setViewportSize({width:560,height:760});
  await picker.locator('#download').waitFor({state:'visible'});
  await picker.waitForFunction(()=>!document.getElementById('download').disabled);
  assert.equal(await picker.locator('#tracks').inputValue(),'v1080');assert.equal(await picker.locator('#audio').inputValue(),'jp');
  await picker.locator('#tracks').selectOption('v720');assert.equal(await picker.locator('#audio').inputValue(),'en');
  checks.push('Trusted picker opens and selects highest quality with matching audio; changing quality updates audio');
  await picker.evaluate(()=>window.scrollTo(0,0));
  await picker.screenshot({path:path.join(run,'quality-picker.png'),fullPage:true});
  await picker.locator('#download').click();await picker.locator('#media-status').filter({hasText:'No media was added'}).waitFor();
  await picker.locator('#download').click();await picker.locator('#media-status').filter({hasText:'queue is running'}).waitFor();
  const requests=await picker.evaluate(()=>testRequests.filter(r=>r.kind==='media_enqueue'));
  assert.equal(requests.length,2);assert.notEqual(requests[0].request_id,requests[1].request_id);assert.equal(requests[1].confirm_destination,true);
  assert.equal(downloads,0);
  checks.push('Location cancel leaves no accepted job; retry uses new ID; successful handoff makes no Chrome download (mocked native replies)');
  await picker.close();
  await page.goto(base+'/blob');await panel.waitFor({state:'visible'});
  const b=await panel.boundingBox();const next=context.waitForEvent('page');await page.mouse.click(b.x+100,b.y+18);const blobPicker=await next;await blobPicker.waitForLoadState();
  await blobPicker.waitForFunction(()=>document.getElementById('sources').options.length>=2);
  const labels=await blobPicker.locator('#sources').innerText();assert.match(labels,/HLS/);assert.doesNotMatch(labels,/fixture-secret/);
  checks.push('Blob player exposes suffixless HLS through response MIME; signed query is hidden from labels');
  await blobPicker.close();
  await page.goto(base+'/iframe');await page.frameLocator('iframe').locator('[data-idmxl-video-panel]').waitFor({state:'visible'});
  checks.push('Embedded iframe player gets its own video panel');
  await worker.evaluate(()=>chrome.storage.local.set({mediaDetection:{enabled:false}}));
  const settings=await context.newPage();await settings.goto(`chrome-extension://${extensionId}/popup.html`);
  await settings.locator('#media-rules').filter({hasText:'Off:'}).waitFor();
  await page.frameLocator('iframe').locator('[data-idmxl-video-panel]').waitFor({state:'hidden'});
  checks.push('Off switch hides existing panels and unregisters future automatic injection');
  const tabId=await worker.evaluate(async url=>(await chrome.tabs.query({url}))[0].id,base+'/iframe');
  await settings.goto(`chrome-extension://${extensionId}/media-setup.html?tab=${tabId}`);
  await settings.locator('#enable-media').click();
  await settings.locator('#media-rules').filter({hasText:'On: this page was scanned'}).waitFor();
  await page.frameLocator('iframe').locator('[data-idmxl-video-panel]').waitFor({state:'visible'});
  checks.push('Enabling video detection scans an already-open page and restores its video button');
  const watch = 'https://www.youtube.com/watch?v=zVmnw-sgJPA';
  await page.route(watch, route => route.fulfill({
    contentType: 'text/html',
    body: '<video width="640" height="360" controls src="blob:https://www.youtube.com/player"></video>',
  }));
  await page.goto(watch);
  await panel.waitFor({state:'visible'});
  const watchBox = await panel.boundingBox();
  const pickerOpened = context.waitForEvent('page');
  await page.mouse.click(watchBox.x + 100, watchBox.y + 18);
  const watchPicker = await pickerOpened;
  await watchPicker.locator('#download').waitFor({state:'visible'});
  await watchPicker.waitForFunction(() => !document.getElementById('download').disabled);
  assert.match(await watchPicker.locator('#sources').innerText(), /Video on youtube\.com/);
  const pageRequest = await watchPicker.evaluate(() => testRequests.find(r => r.kind === 'media_inspect'));
  assert.equal(pageRequest.source_kind, 'page');
  assert.equal(pageRequest.url, watch);
  await watchPicker.close();
  checks.push('A YouTube-style blob player opens the page resolver through the normal video button');
  assert.deepEqual(errors,[]);
  console.log(JSON.stringify({passed:checks.length,checks,run,errors},null,2));
  await fs.writeFile(path.join(run,'result.json'),JSON.stringify({passed:checks.length,checks,errors},null,2));
} finally {
  await context?.close();await new Promise(resolve=>server.close(resolve));
}
