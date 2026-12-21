import test from 'node:test';
import assert from 'node:assert/strict';
import { FlowHistory, copyBlock } from '../src/lib/flowHistory.ts';
const base = {name:'First', description:'', graph:{nodes:[],edges:[]}};
const joined = {...base, graph:{...base.graph, edges:[{id:'edge', source:'a', target:'b'}]}};
test('undo and redo an edge, distinguish saved and unsaved states, discard alternate futures', () => {
  const h = new FlowHistory(base);
  h.checkpoint(base);
  assert.deepEqual(h.step(joined, 'undo'),base);
  assert.equal(h.isDirty(base),false);
  assert.deepEqual(h.step(base,'redo'),joined);
  h.markSaved(joined);
  assert.equal(h.isDirty(h.step(joined,'undo')),true);
  h.checkpoint(base);
  assert.equal(h.canRedo,false);
  assert.equal(h.step(base,'redo'),undefined);
});
test('group typing, keep unrelated edits separate and bound retained snapshots', () => {
  const h = new FlowHistory(base);
  h.checkpoint(base,'name',10);
  h.checkpoint({...base,name:'A'},'name',100);
  h.checkpoint({...base,name:'Ab'},'description',110);
  assert.equal(h.step(joined,'undo').name,'Ab');
  assert.equal(h.step(joined,'undo').name,'First');
  assert.equal(h.canUndo,false);
  for(let i=0;i<100;i++) h.checkpoint({...base,name:String(i)});
  for(let i=0;i<80;i++) assert.equal(h.step(base,'undo').name,String(99-i));
  assert.equal(h.canUndo,false);
});
test('duplicate nested settings without sharing values or copying singleton blocks', () => {
  const node={id:'n',blockType:'ffmpeg_video',position:{x:2,y:4},config:{options:[2]}};
  const copy=copyBlock(node,'new');
  copy.config.options[0]=3;
  assert.equal(node.config.options[0],2);
  assert.equal(copy.id,'new');
  assert.notDeepEqual(copy.position,node.position);
  for (const blockType of ['input_file','on_flow_error']) assert.equal(copyBlock({...node,blockType},'x'),null);
});
test('node and edge notifications coalesce but rapid separate deletes do not', () => {
  const h = new FlowHistory(joined);
  h.checkpoint(joined,'delete',1);
  h.checkpoint(joined,'delete',1);
  h.checkpoint(base,'delete',2);
  assert.deepEqual(h.step({...base,name:'after'},'undo'),base);
  assert.deepEqual(h.step(base,'undo'),joined);
  assert.equal(h.canUndo,false);
});
