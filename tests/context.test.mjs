import {test} from 'node:test';
import assert from 'node:assert/strict';
import {contextFor} from '../web/context.js';

const section = heading => ({heading, blocks:[{paragraph: heading}]});
const root = {id: 'root', question: 'Compare fruit', sections: [section('Apple'), section('Pear')]};
const focus = {turn: 'root', section: 0};
const reply = {id: 'reply', parent: focus, question: 'Varieties?', sections: [section('Gala'), section('Fuji')]};
const sibling = {id: 'sibling', parent: focus, question: 'Colors?', sections: [section('Green')]};
const later = {id: 'later', question: 'Anything else?', sections: [section('Orange')]};
const turns = [root, reply, sibling, later];

test('nested context includes just the selected path in chronological order', () => {
  assert.deepEqual(contextFor(turns, {turn: 'reply', section: 1}), [
    {question: root.question, focused: true, sections: [section('Apple')]},
    {question: reply.question, focused: true, sections: [section('Fuji')]},
  ]);
  assert.equal(contextFor(turns, focus).length, 1);
});

test('main chat skips all branches, the guide and incomplete turns', () => {
  const history = contextFor([{...root, guide:true}, ...turns, {error:'Stopped'}], null);
  assert.deepEqual(history, [root, later].map(({question, sections}) => ({question, sections, focused:false})));
});

test('broken or cyclic references cannot send the entire conversation', () => {
  assert.throws(() => contextFor(turns, {turn:'root',section:2}));
  assert.throws(() => contextFor([{...root, parent:focus}], focus));
});
