const {test} = require('node:test');
const assert = require('node:assert/strict');
const event = () => {const handlers=new Set(); return {handlers,addListener:fn=>handlers.add(fn),removeListener:fn=>handlers.delete(fn),emit:(...args)=>{for(const fn of handlers)fn(...args);}};};
async function fixture(options={}) {
  const {createMediaDiscovery}=await import('./media-discovery.js');
  const data=options.data||{}, local=options.local||{}, calls=[], records=[];let permitted=true, clock=10000, serial=0;
  const api={runtime:{id:'extension',getURL:p=>'chrome-extension://extension/'+p,onMessage:event()},
    storage:{session:{get:async()=>structuredClone(data),set:async value=>{Object.assign(data,structuredClone(value));calls.push('session');}},local:{get:async()=>structuredClone(local)}},
    permissions:{contains:async()=>permitted,onAdded:event(),onRemoved:event()},
    scripting:{getRegisteredContentScripts:async()=>records,registerContentScripts:async entries=>records.push(...entries),unregisterContentScripts:async()=>records.splice(0)},
    tabs:{get:async id=>({id,url:'https://example.com/watch',title:'Example',incognito:id===99}),sendMessage:async()=>{},onRemoved:event(),onUpdated:event()},
    windows:{create:async value=>{calls.push(value);return {id:7};},update:async()=>{calls.push('focus');}},webRequest:{onHeadersReceived:event()}};
  const manager=createMediaDiscovery(api,{now:()=>clock,uuid:()=>`candidate-${++serial}`});
  const starting=manager.start();
  const response=(url,type='video/mp4',extra={})=>api.webRequest.onHeadersReceived.emit({tabId:1,frameId:0,documentId:'doc',url,method:'GET',statusCode:200,responseHeaders:[{name:'Content-Type',value:type}],...extra});
  response('https://cdn.example/start.mp4'); // Cold-worker event must survive async setup.
  await starting;await manager.idle();
  async function message(value,sender={id:'extension',url:api.runtime.getURL('popup.html')}) {
    const pending=[];
    for(const handler of api.runtime.onMessage.handlers) {let resolve;const p=new Promise(r=>resolve=r);if(handler(value,sender,resolve))pending.push(p);}
    return pending.length?Promise.race(pending):null;
  }
  return {api,data,local,calls,records,manager,response,message,setTime:v=>clock=v,setPermission:v=>permitted=v,
    content:{id:'extension',url:'https://example.com/watch',tab:{id:1},frameId:0,documentId:'doc'}};
}
test('detects suffixless HLS/DASH MIME and direct files but excludes segments and failed/POST/incognito traffic',async()=>{
  const f=await fixture();
  f.response('https://cdn.example/playlist?token=secret','application/vnd.apple.mpegurl');
  f.response('https://cdn.example/manifest','application/dash+xml');
  f.response('https://cdn.example/unflagged-private.mp4','video/mp4',{tabId:99});
  for(const [url,mime,extra] of [['https://cdn.example/seg.m4s','video/mp4',{}],['https://cdn.example/chunk.ts','video/mp2t',{}],['https://cdn.example/login.mp4','video/mp4',{statusCode:403}],['https://cdn.example/post.mp4','video/mp4',{method:'POST'}],['https://cdn.example/private.mp4','video/mp4',{incognito:true}],['https://user:secret@example.com/x.mp4','video/mp4',{}]]) f.response(url,mime,extra);
  await f.manager.idle();const result=await f.message({kind:'media-list',tabId:1});
  assert.deepEqual(result.sources.map(c=>c.kind),['direct','hls','dash','page']);
  assert.equal(result.sources[1].url,'https://cdn.example/playlist?token=secret');
  assert.equal(f.data.mediaCandidates[99],undefined);
  assert.equal(f.records[0].allFrames,true);
});
test('a repeated range response is deduplicated without writing storage for every chunk',async()=>{
  const f=await fixture();const writes=f.calls.filter(x=>x==='session').length;
  for(let i=0;i<100;i++)f.response('https://cdn.example/start.mp4','video/mp4',{statusCode:206});
  await f.manager.idle();assert.equal(f.calls.filter(x=>x==='session').length,writes);
  assert.equal((await f.message({kind:'media-list',tabId:1})).sources.filter(s=>s.kind!=='page').length,1);
});
test('content scripts receive counts only, cannot list secret URLs or request a native download',async()=>{
  const f=await fixture();f.response('https://cdn.example/a.m3u8?secret=abc');await f.manager.idle();
  const value=await f.message({kind:'media-elements',sources:[{url:'blob:private'},{url:'https://example.com/video.webm'}],title:'Video'},f.content);
  assert.equal(value.count,3);assert.equal(Object.keys(value).join(','),'enabled,count');
  assert.deepEqual(await f.message({kind:'media-list',tabId:1},f.content),{accepted:false});
  assert.deepEqual(await f.message({kind:'media-enqueue',url:'https://attack.example'},f.content),{accepted:false});
  assert.equal(await f.message({kind:'media-list',tabId:1},{...f.content,id:'attacker'}),null);
});
test('panel opens one trusted picker per tab/frame and never starts a transfer',async()=>{
  const f=await fixture();assert.equal((await f.message({kind:'media-open'},f.content)).accepted,true);
  assert.equal((await f.message({kind:'media-open'},f.content)).accepted,true);
  const windows=f.calls.filter(x=>x?.url);assert.equal(windows.length,1);
  assert.equal(windows[0].url,'chrome-extension://extension/media.html?tab=1&frame=0');assert.ok(f.calls.includes('focus'));
});
test('bounded candidates survive worker restart but navigation, tab close, expiry and permission removal clear them',async()=>{
  const f=await fixture();for(let i=0;i<50;i++)f.response(`https://cdn.example/${i}.mp4`);await f.manager.idle();
  assert.equal((await f.message({kind:'media-list',tabId:1})).sources.filter(s=>s.kind!=='page').length,24);
  const again=await fixture({data:structuredClone(f.data)});assert.equal((await again.message({kind:'media-list',tabId:1})).sources.filter(s=>s.kind!=='page').length,24);
  again.api.tabs.onUpdated.emit(1,{url:'https://example.com/next'});await again.manager.idle();assert.deepEqual((await again.message({kind:'media-list',tabId:1})).sources.map(s=>s.kind),['page']);
  f.setTime(2000000);assert.deepEqual((await f.message({kind:'media-list',tabId:1})).sources.map(s=>s.kind),['page']);
  f.response('https://cdn.example/new.mp4');await f.manager.idle();f.api.tabs.onRemoved.emit(1);await f.manager.idle();assert.deepEqual(f.data.mediaCandidates,{});
  f.setPermission(false);f.api.permissions.onRemoved.emit();await f.manager.idle();assert.equal(f.records.length,0);assert.equal(f.api.webRequest.onHeadersReceived.handlers.size,0);
});
test('off switch leaves normal download permission unchanged and suppresses detection',async()=>{
  const f=await fixture();f.local.mediaDetection={enabled:false};assert.deepEqual(await f.message({kind:'media-state'}),{enabled:false,permitted:true,ready:false});
  f.response('https://example.com/no.mp4');await f.manager.idle();assert.deepEqual(f.data.mediaCandidates,{});
  assert.equal((await f.message({kind:'media-open'},f.content)).accepted,false);
});
test('the setup page can check optional access but cannot list videos or open a picker',async()=>{
  const f=await fixture();
  const setup={id:'extension',url:f.api.runtime.getURL('media-setup.html?tab=1')};
  assert.deepEqual(await f.message({kind:'media-state'},setup),{enabled:true,permitted:true,ready:true});
  assert.deepEqual(await f.message({kind:'media-list',tabId:1},setup),{accepted:false});
  assert.deepEqual(await f.message({kind:'media-open',tabId:1},setup),{accepted:false});
  f.setPermission(false);
  assert.deepEqual(await f.message({kind:'media-state'},setup),{enabled:false,permitted:false,ready:false});
});
test('YouTube playback can expose a page source without a direct media URL',async()=>{
  const f=await fixture();
  const url='https://www.youtube.com/watch?v=zVmnw-sgJPA&list=ignored';
  f.api.tabs.get=async id=>({id,url,incognito:false,title:'Test video'});
  const result=await f.message({kind:'media-elements',sources:[]},{...f.content,url});
  assert.equal(result.count,2);
  const page=await f.message({kind:'media-list',tabId:1});
  const source=page.sources.find(candidate=>candidate.kind==='page');
  assert.equal(source.preferred,true);
  assert.equal(source.url,'https://www.youtube.com/watch?v=zVmnw-sgJPA');
});
test('iframe and document matching avoid returning another player document in the frame',async()=>{
  const f=await fixture();f.response('https://cdn.example/iframe.m3u8','application/vnd.apple.mpegurl',{frameId:3,documentId:'inner'});await f.manager.idle();
  assert.equal((await f.message({kind:'media-elements',sources:[]},{...f.content,frameId:3,documentId:'inner'})).count,1);
  assert.equal((await f.message({kind:'media-elements',sources:[]},{...f.content,frameId:3,documentId:'new-inner'})).count,0);
  assert.equal((await f.message({kind:'media-list',tabId:99})).sources.length,0);
});
test('quality defaults choose highest resolution and HLS audio is restricted to its matching group',async()=>{
  const {preferredTrack,matchingAudio,mediaLabel,mediaError}=await import('./media-model.js');
  const choices=[{id:'audio-en',role:'audio',group:'en'},{id:'low',role:'video',height:360,group:'en'},{id:'high',role:'video',height:2160,group:'ja'},{id:'audio-ja',role:'audio',group:'ja'}];
  assert.equal(preferredTrack(choices).id,'high');assert.deepEqual(matchingAudio({kind:'hls',choices},choices[2]).map(c=>c.id),['audio-ja']);
  assert.equal(matchingAudio({kind:'dash',choices},choices[2]).length,2);
  assert.doesNotMatch(mediaLabel({url:'https://example.com/video?token=secret',kind:'hls'}),/secret|token/);
  assert.match(mediaError({error:'user_cancelled'}),/No media was added/);
});
