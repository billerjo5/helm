import test from 'node:test';
import assert from 'node:assert/strict';
import {showTrendPoint, trendConfig, trendRows, trendView} from '../src/lib/jobTrends.ts';
import {effectiveLayouts, moveWidgetInLayout, parseImportedLayout, resourcePin, updateWidgetInLayout} from '../src/lib/dashboards.ts';

test('layout export and import preserve filters and pins without affecting a neighboring panel', () => {
  const layout = {id:'audit',name:'Audit',historyRange:'30d',widgets:[
    {id:'a',kind:'job_trends',libraryId:'a&b',settings:{nodeId:'worker 2',jobType:'transcode',source:'all',script:'recorded'}},
    {id:'b',kind:'job_trends'},
  ]};
  const edited = updateWidgetInLayout(layout,'a',{range:'7d'});
  const saved = parseImportedLayout(JSON.stringify(edited),[]);
  const a = trendConfig(saved.widgets[0],saved.historyRange);
  const b = trendConfig(saved.widgets[1],saved.historyRange);
  assert.equal(a.groupBy,'hour');
  assert.equal(a.range,'7d');
  assert.equal(b.range,'30d');
  assert.equal(b.source,'standard');
  assert.equal(b.script,'');
  assert.equal(b.groupBy,'day');
  assert.equal(layout.widgets[0].range, undefined);
  assert.deepEqual(Object.fromEntries(new URLSearchParams(a.query)), {
    libraryId:'a&b',nodeId:'worker 2',jobType:'transcode',source:'all',script:'recorded',limit:'200',groupBy:'hour',range:'7d',
  });
  assert.doesNotMatch(b.query,/nodeId|libraryId|jobType/);
});

test('chart guardrails discard incompatible, duplicate or unrecognized measures and styles', () => {
  const config = trendConfig({range:'invalid',settings:{bucket:'constructor',style:'stacked',
    metrics:['failed','failed','meanSecs','jobs','succeeded','grew','unknown'], cumulative:true}});
  assert.deepEqual(config.metrics,['failed','jobs','succeeded']);
  assert.equal(config.style,'bar');
  assert.equal(config.range,'24h');
  assert.equal(config.groupBy,'hour');
  assert.equal(trendConfig({settings:{metrics:['failurePct'],cumulative:true}}).cumulative,false);
  assert.equal(trendConfig({settings:{metrics:['p95Secs'],cumulative:true}}).cumulative,false);
  assert.equal(trendConfig({settings:{style:'stacked'}}).style,'stacked');
});

test('UTC series fill quiet buckets, preserve undefined rates and stop before the exclusive endpoint', () => {
  const report = {from:'2024-02-28T12:00:00Z',until:'2024-03-02T00:00:00Z',truncated:false,groups:[
    {id:'2024-02-28',metrics:{jobs:2,failurePct:50}},
    {id:'2024-03-01',metrics:{jobs:3,failurePct:0}},
  ]};
  const conf = (metric) => trendConfig({settings:{bucket:'day',metrics:[metric],cumulative:true}});
  assert.deepEqual(trendRows(report,conf('jobs')).map(r=>r.jobs),[2,2,5]);
  assert.deepEqual(trendRows(report,conf('failurePct')).map(r=>r.failurePct),[50,null,0]);
  assert.deepEqual(trendRows({...report,truncated:true},conf('jobs')).map(r=>r.jobs),[2,0,3]);
  const weekly = trendRows(report,trendConfig({settings:{bucket:'week'}}));
  assert.deepEqual(weekly.map(r=>r.id),['2024-02-26']);
  const monthly = trendRows(report,trendConfig({settings:{bucket:'month'}}));
  assert.deepEqual(monthly.map(r=>r.id),['2024-02-01','2024-03-01']);
});

test('script jobs overlap sources, while standard and automation attempts can stack', () => {
  const settings = {source:'all', metrics:['standardJobs','automationJobs'], style:'stacked', cumulative:true};
  const config = trendConfig({settings});
  assert.equal(config.style,'stacked');
  const stacked = metrics => trendConfig({settings:{...settings,metrics}}).style;
  assert.equal(stacked(['transcodeJobs','healthCheckJobs']),'stacked');
  assert.equal(stacked(['transcodeJobs','automationJobs']),'bar');
  const overlap = trendConfig({settings:{...settings,metrics:[...settings.metrics,'scriptJobs']}});
  assert.equal(overlap.style,'bar');
  const report = {from:'2024-03-01T00:00:00Z', until:'2024-03-01T02:00:00Z', groups:[
    {id:'2024-03-01 00:00',metrics:{standardJobs:3,automationJobs:2,scriptJobs:4}},
    {id:'2024-03-01 01:00',metrics:{standardJobs:1,automationJobs:2,scriptJobs:0}},
  ]};
  assert.deepEqual(trendRows(report,overlap)[1],{
    id:'2024-03-01 01:00', standardJobs:4, automationJobs:4, scriptJobs:4,
  });
  const legacy = trendConfig({settings:{source:'constructor',script:'unknown'}});
  assert.equal(legacy.source,'standard');
  assert.equal(legacy.script,'');
});

test('isolated values stay visible on long lines and areas without bridging null buckets', () => {
  for (const key of ['failurePct', 'p95Secs']) {
    const report = {from:'2024-03-01T00:00:00Z', until:'2024-03-02T00:00:00Z', groups:[
      {id:'2024-03-01 00:00',metrics:{[key]:1}},
      {id:'2024-03-01 07:00',metrics:{[key]:0}},
      {id:'2024-03-01 18:00',metrics:{[key]:2}},
      {id:'2024-03-01 19:00',metrics:{[key]:3}},
      {id:'2024-03-01 23:00',metrics:{[key]:4}},
    ]};
    const rows = trendRows(report,trendConfig({settings:{bucket:'hour',metrics:[key]}}));
    assert.equal(rows.length,24);
    assert.deepEqual(rows.flatMap((_,i) => showTrendPoint(rows,key,i) ? [i] : []),[0,7,23]);
    assert.deepEqual(rows.slice(6,9).map(row => row[key]),[null,0,null]);
    assert.equal(showTrendPoint(rows.slice(18,20),key,0),true);
  }
});

test('a quiet current period retains previous totals without generating chart or CSV rows', () => {
  const config = trendConfig({settings:{metrics:['jobs','scriptJobs']}});
  const report = {current:{jobs:0,scriptJobs:0},previous:{jobs:7,scriptJobs:2},groups:[]};
  assert.deepEqual(trendView(report,config), {rows:[],summaries:[
    {key:'jobs', current:0, previous:7},
    {key:'scriptJobs', current:0, previous:2},
  ]});
  assert.deepEqual(trendView(undefined,config),{rows:[],summaries:[]});
});

test('missing and duplicate widget IDs are repaired on workspace load and import before edits', () => {
  const raw = {id:'ops',name:'Ops',widgets:[
    {kind:'job_trends'}, {id:'job_trends-1',kind:'job_trends'},
    {id:'x',kind:'worker_history'}, {id:' x ',kind:'job_trends'},
    {kind:'job_trends'}, {id:'x',kind:'job_trends'},
  ]};
  const loaded = effectiveLayouts({layouts:[raw]})[0];
  const imported = parseImportedLayout(JSON.stringify(raw),[]);
  for (const layout of [loaded, imported]) {
    const ids = layout.widgets.map(w => w.id);
    assert.equal(new Set(ids).size,6);
    assert.ok(ids.every(Boolean));
    assert.equal(ids[1],'job_trends-1');
    assert.equal(ids[2],'x');
    const edited = updateWidgetInLayout(layout,ids[3],{range:'90d'});
    assert.deepEqual(edited.widgets.filter(w => w.range).map(w => w.id),[ids[3]]);
    const moved = moveWidgetInLayout(edited,3,-1);
    const saved = parseImportedLayout(JSON.stringify(moved),[]);
    assert.deepEqual(saved.widgets.map(w => w.id),moved.widgets.map(w => w.id));
    assert.equal(saved.widgets[2].range,'90d');
  }
  assert.equal(raw.widgets[0].id,undefined);
});

test('invalid pins follow dashboard changes and trend-only periods remain valid for job panels', () => {
  const layout = parseImportedLayout(JSON.stringify({name:'Ops',historyRange:'30d',widgets:[
    {kind:'resource_history',range:'90d'}, {kind:'worker_history',range:'365d'},
    {kind:'job_trends',range:'invalid'}, {kind:'job_trends',range:'90d'},
  ]}),[]);
  for (const shared of [layout.historyRange,'7d']) {
    for (const w of layout.widgets.slice(0,2)) {
      assert.equal(resourcePin(w.range),undefined);
      assert.equal(resourcePin(w.range) ?? shared,shared);
    }
    const inherited = trendConfig(layout.widgets[2],shared);
    assert.equal(inherited.pin,undefined);
    assert.equal(inherited.range,shared);
    assert.equal(new URLSearchParams(inherited.query).get('range'),shared);
    const pinned = trendConfig(layout.widgets[3],shared);
    assert.equal(pinned.pin,'90d');
    assert.equal(pinned.range,'90d');
  }
  assert.equal(resourcePin('180d'),'180d');
});
