#!/usr/bin/env node
const fs = require('node:fs');
const { basename } = require('node:path');
const assert = require('node:assert/strict');
const path = process.cwd(),
  name = basename(path);
fs.appendFileSync(process.env.RUN_LOG, name + ' ' + process.pid + '\n');
const send = (msg) => console.log(JSON.stringify(msg));
const notify = (method, params) => send({ method, params: { threadId: 'thread', ...params } });
let timer;
function onSignal(file, callback) {
  timer = setInterval(() => {
    if (!fs.existsSync(process.env.XDG_STATE_HOME + '/' + file)) return;
    clearInterval(timer);
    callback();
  }, 25);
}
function done(text) {
  notify('item/completed', {
    item: {
      type: 'agentMessage',
      text: JSON.stringify({ sections: [{ heading: name, blocks: [{ paragraph: text }] }] }),
    },
  });
  notify('turn/completed', { turn: { status: 'completed' } });
}
require('node:readline')
  .createInterface({ input: process.stdin })
  .on('line', (line) => {
    const { id, method, params, result } = JSON.parse(line);
    const reply = (result) => send({ id, result });
    if (method === 'initialize') reply({});
    if (method === 'account/read') reply({ requiresOpenaiAuth: false });
    if (method === 'model/list') reply({ data: [{ model: name, displayName: name }] });
    if (method === 'mcpServerStatus/list') reply({ data: [{ name, tools: { sample: {} } }] });
    if (method === 'thread/start') {
      assert.equal(params.cwd, path);
      reply({ model: name, thread: { id: 'thread' } });
    }
    if (method === 'turn/start') {
      assert.equal(params.outputSchema.type, 'object');
      const { question, history } = JSON.parse(params.input[0].text);
      reply({ turn: { id: 'turn' } });
      if (question === 'approval') {
        onSignal('review', () =>
          send({
            id: 42,
            method: 'item/commandExecution/requestApproval',
            params: { threadId: 'thread', command: 'sample command' },
          }),
        );
      } else {
        const respond = () => done(name + ' ' + question + ' ' + history.length);
        if (['slow', 'cancel', 'detached'].includes(question)) onSignal(question, respond);
        else respond();
      }
    }
    if (method === 'turn/interrupt') {
      clearInterval(timer);
      reply({});
      notify('turn/completed', { turn: { status: 'interrupted' } });
    }
    if (id === 42) {
      fs.appendFileSync(process.env.RUN_LOG + '.decisions', name + ' ' + result.decision + '\n');
      done(name + ' ' + result.decision);
    }
    if (method === 'thread/unsubscribe') reply({});
  });
