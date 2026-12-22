import test from 'node:test';
import assert from 'node:assert/strict';
import {trendConfig, trendRows} from '../src/lib/jobTrends.ts';
import {parseImportedLayout, updateWidgetInLayout} from '../src/lib/dashboards.ts';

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
