"use strict";
const $=id=>document.getElementById(id);
async function api(path,body){const r=await fetch(path,body===undefined?{}:{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});const v=await r.json();if(!r.ok)throw Error(v.error||r.statusText);return v;}
function field(label,value,type,attrs){const l=document.createElement('label');l.textContent=label;const i=document.createElement('input');i.type=type||'text';i.value=value??'';for(const [k,v] of Object.entries(attrs||{}))i.setAttribute(k,v);l.append(i);return [l,i];}
const only=location.pathname.match(/\/setup\/v1\/telescope\/(\d+)\/setup/);
function panel(row){
  const p=row.profile,section=document.createElement('div');section.className='panel';
  const h=document.createElement('h3');h.textContent=`${row.name} · Telescope ${row.slot}`;
  const state=document.createElement('p');state.textContent=row.connected?`Connected${row.identity?` · ${row.identity.model} ${row.identity.firmware}`:''}`:'Disconnected';
  const [pl,port]=field('Serial port',p.port,'text',{placeholder:'COM4 or /dev/ttyUSB0'});
  const [bl,baud]=field('Baud rate (blank for the default)',p.baud,'number',{min:1200,max:921600});
  const [tl,tcp]=field('Network address',p.tcp,'text',{placeholder:p.vendor==='10micron'?'192.168.1.20:3490':'HOST:PORT'});
  const [al,lat]=field('Site latitude (°, north positive)',p.site?.latitude,'number',{step:'any',min:-90,max:90});
  const [ol,lon]=field('Site longitude (°, east positive)',p.site?.longitude,'number',{step:'any',min:-180,max:180});
  const [el,elev]=field('Site elevation (m)',p.site?.elevation,'number',{step:'any'});
  const hint=document.createElement('p');hint.className='hint';
  hint.textContent=p.vendor==='skywatcher'?'Sky-Watcher pointing is computed from this computer\'s clock and the site, so the site is required.':'Clients such as NINA can also set the site and time once connected.';
  const save=document.createElement('button');save.className='primary';save.textContent='Save';save.disabled=row.connected;
  save.onclick=async()=>{try{const num=i=>i.value===''?null:Number(i.value);const site=lat.value===''&&lon.value===''?null:{latitude:num(lat),longitude:num(lon),elevation:num(elev)??0};
    await api(`/setup/api/mounts/${row.slot}`,{port:port.value||null,tcp:tcp.value||null,baud:num(baud),site});$('status').textContent=`Telescope ${row.slot} saved.`;load();}catch(e){$('status').textContent=e.message;}};
  section.append(h,state,pl,bl,tl,al,ol,el,hint,save);
  if(!only){const a=document.createElement('a');a.href=`/setup/v1/telescope/${row.slot}/setup`;a.textContent=' Open on its own →';section.append(a);}
  return section;
}
async function load(){try{let rows=await api('/setup/api/mounts');if(only)rows=rows.filter(r=>r.slot===Number(only[1]));$('mounts').replaceChildren();if(!rows.length){const p=document.createElement('p');p.textContent='No mounts configured. Add your first mount above.';$('mounts').append(p);}for(const row of rows)$('mounts').append(panel(row));}catch(e){$('status').textContent=e.message;}}
$('add-mount').onclick=async()=>{try{$('add-mount').disabled=true;await api('/setup/api/mounts',{vendor:$('vendor').value});$('add-mount').disabled=false;load();}catch(e){$('status').textContent=e.message;$('add-mount').disabled=false;}};
fetch('/setup/api/state').then(r=>r.json()).then(s=>{$('simulation').hidden=!s.simulation;}).catch(()=>{});
load();
