import { contextFor } from './context.js';

const $ = id => document.getElementById(id);
const thread = $('thread'), question = $('question'), dialog = $('dialog'), details = $('details');
const mobile = matchMedia('(max-width: 760px)');

const guide = {
  id: 'guide', title: 'Getting started', turns: [{
    id: 'intro', guide: true, question: 'How does Browdex work?',
    sections: [
      {heading: 'Reply to any section', blocks: [{paragraph: 'Click this section to ask a follow-up. Your question and its answer will appear right here, in a nested thread.'}]},
      {heading: 'Work with local files', blocks: [{paragraph: 'Ask Codex to explore your project, explain code, or run a command. Choose Workspace write below to let it edit files.'}]},
      {heading: 'Use MCP tools', blocks: [{paragraph: 'Codex can call tools from your configured MCP servers. Open MCP servers above to see what’s available.'}]},
    ],
  }],
};
const projects = new Map();
let active, directory, port;
const lastProject = 'browdex:active-project';

function projectState({id, path}) {
  const storageKey = 'browdex:' + path;
  const saved = JSON.parse(sessionStorage.getItem(storageKey) || 'null');
  const chats = saved?.chats?.length ? saved.chats : [structuredClone(guide)];
  const name = path.split(/[\\/]/).filter(Boolean).pop() || path;
  return {
    id, path, name, storageKey, chats,
    chat: chats.find(c => c.id === saved?.active) || chats[0],
    folded: new Set(), target: null, pending: null, requests: [],
    draft: '', scroll: 0, model: '', access: 'read', models: [],
    socket: null, connected: false, loadingServers: false, error: '', unread: false,
  };
}
// Tailnet HTTP pages do not have the secure-context-only randomUUID API.
function newId() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('');
}

function node(tag, cls, text) {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  if (text != null) el.textContent = text;
  return el;
}

function icon(id) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const use = document.createElementNS(svg.namespaceURI, 'use');
  use.setAttribute('href', '#' + id);
  svg.setAttribute('aria-hidden', 'true');
  svg.append(use);
  return svg;
}

function button(label, cls, action, symbol) {
  const el = node('button', cls, label);
  el.type = 'button';
  if (symbol) el.prepend(icon(symbol));
  el.onclick = action;
  return el;
}

function notice(text) {
  $('notice').textContent = text;
  $('notice').hidden = !text;
}

function save(project = active) {
  try {
    sessionStorage.setItem(project.storageKey, JSON.stringify({
      chats: project.chats.map(c => ({...c, turns: c.turns.filter(t => t !== project.pending)})),
      active: project.chat.id,
    }));
  } catch {
    notice('The tab’s storage is full. New messages will be lost on reload.');
  }
}

function sidebar() {
  const term = $('search-projects').value.trim().toLowerCase();
  const nav = $('projects');
  nav.replaceChildren();
  for (const p of projects.values()) {
    if (!p.path.toLowerCase().includes(term)) continue;
    const item = button('', p === active ? 'active' : '', () => switchProject(p), 'folder');
    const label = node('span', 'name');
    const path = node('small');
    path.append(node('bdi', '', p.path));
    label.append(node('strong', '', p.name), path);
    item.append(label);
    const state = p.requests.length ? 'review' : p.pending ? 'busy' : p.error ? 'offline' : p.unread ? 'unread' : '';
    item.title = p.path;
    if (p === active) item.setAttribute('aria-current', 'true');
    if (state) {
      const text = {review:'Needs your input', busy:'Working', offline:'Disconnected', unread:'New reply'}[state];
      const marker = node('span', 'project-marker ' + state);
      marker.setAttribute('role', 'img');
      marker.setAttribute('aria-label', text);
      item.title += ' · ' + text;
      item.append(marker);
    }
    nav.append(item);
  }
  if (!nav.children.length) nav.append(node('p', 'muted', 'No projects found'));
}

function switchProject(p) {
  document.body.classList.remove('show-nav');
  if (active === p) return;
  if (active) {
    active.draft = question.value;
    active.scroll = $('scroll').scrollTop;
    active.access = $('access').value;
    active.model = $('model').value;
  }
  active = p;
  p.unread = false;
  sessionStorage.setItem(lastProject, p.path);
  $('project-title').textContent = p.name;
  $('project-title').title = p.path;
  $('workspace').textContent = p.name;
  $('workspace').title = p.path;
  $('settings').disabled = false;
  question.value = p.draft;
  $('access').value = p.access;
  $('access').onchange();
  displayModels();
  $('focus-bar').hidden = !p.target;
  if (p.target) {
    const parent = p.chat.turns.find(t => t.id === p.target.turn);
    $('focus-bar').querySelector('span').textContent = 'Replying to ' + parent.sections[p.target.section].heading;
  }
  question.placeholder = p.target ? 'Ask about this section…' : 'Ask Codex anything…';
  if (!p.socket) connect(p);
  statusBar();
  render();
  resize();
  $('scroll').scrollTop = p.scroll;
  if (p.jumpTo) {
    $('turn-' + p.jumpTo)?.scrollIntoView({block: 'start'});
    p.jumpTo = null;
  }
  if (p.requests.length) review();
}

function chatMenu() {
  const list = $('chats');
  list.replaceChildren();
  for (const c of active.chats) {
    const item = button('', c === active.chat ? 'active' : '', () => {
      $('history-menu').hidePopover();
      openChat(c);
    }, c.id === 'guide' ? 'book' : 'chat');
    item.append(node('span', '', c.title));
    item.title = c.title;
    list.append(item);
  }
}

function openChat(c) {
  if (!active || active.pending || active.chat === c) return;
  active.chat = c;
  document.body.classList.remove('show-nav');
  clearTarget();
  question.value = '';
  resize();
  render();
  save();
  $('scroll').scrollTop = c.id === 'guide' ? 0 : $('scroll').scrollHeight;
}

function newChat() {
  if (!active || active.pending) return;
  openChat({id: newId(), title: 'New chat', turns: []});
  question.focus();
}

function clearTarget() {
  active.target = null;
  thread.querySelector('.selected')?.classList.remove('selected');
  $('focus-bar').hidden = true;
  question.placeholder = 'Ask Codex anything…';
}

function selectSection(turn, i, card) {
  if (active.pending) return;
  clearTarget();
  active.target = {turn: turn.id, section: i};
  card.classList.add('selected');
  $('focus-bar').hidden = false;
  $('focus-bar').querySelector('span').textContent = 'Replying to ' + turn.sections[i].heading;
  question.placeholder = 'Ask about this section…';
  question.focus({preventScroll: true});
  card.scrollIntoView({block: 'nearest'});
}

function link(label, href) {
  if (!/^https?:\/\//i.test(href)) return node('span', '', label);
  const a = node('a', '', label);
  a.href = href;
  a.target = '_blank';
  a.rel = 'noopener noreferrer';
  return a;
}

function block(data) {
  if ('paragraph' in data) return node('p', '', data.paragraph);
  if (data.bullets) {
    const ul = node('ul');
    for (const item of data.bullets) ul.append(node('li', '', item));
    return ul;
  }
  if ('code' in data) {
    const box = node('div', 'code');
    const bar = node('div', 'code-bar', data.language || 'Code');
    const copy = button('Copy', '', async () => {
      try {
        await navigator.clipboard.writeText(data.code);
        copy.textContent = 'Copied';
      } catch {
        // Clipboard access may be unavailable on HTTP. Leave the code selected for manual copy.
        window.getSelection().selectAllChildren(pre);
        copy.textContent = 'Code selected';
      }
      setTimeout(() => copy.replaceChildren(icon('copy'), 'Copy'), 1500);
    }, 'copy');
    bar.append(copy);
    const pre = node('pre');
    pre.append(node('code', '', data.code));
    box.append(bar, pre);
    return box;
  }
  if (data.columns) {
    const box = node('div', 'table');
    const table = node('table');
    for (const [i, row] of [data.columns, ...data.rows].entries()) {
      const tr = node('tr');
      for (const text of row) tr.append(node(i ? 'td' : 'th', '', text));
      table.append(tr);
    }
    box.append(table);
    return box;
  }
  return link(data.label, data.url);
}

function section(turn, data, i, depth) {
  const wrapper = node('div', 'section');
  const card = node('section', turn.guide ? 'card sample' : 'card');
  if (active.target?.turn === turn.id && active.target.section === i) card.classList.add('selected');
  const select = () => selectSection(turn, i, card);
  const reply = button('Reply', 'reply', select, 'reply');
  reply.setAttribute('aria-label', 'Reply to ' + data.heading);
  reply.disabled = !!active.pending;
  card.onclick = event => {
    if (!event.target.closest('button, a, pre, table') && !window.getSelection().toString()) select();
  };
  if (turn.guide) {
    const tile = node('span', 'tile');
    tile.append(icon(['branch','terminal','plug'][i]));
    card.append(tile);
  }
  const content = node('div', 'content');
  content.append(node('h3', '', data.heading), ...data.blocks.map(block));
  card.append(content, reply);
  wrapper.append(card);

  const children = active.chat.turns.filter(t => t.parent?.turn === turn.id && t.parent.section === i);
  if (children.length) {
    const branch = node('div', 'branch');
    const key = turn.id + ':' + i;
    const list = node('div', 'children');
    const count = children.length;
    const toggle = button(count + (count === 1 ? ' reply' : ' replies'), 'fold', () => {
      if (list.hidden) active.folded.delete(key);
      else {
        if (list.querySelector('.selected')) clearTarget();
        active.folded.add(key);
      }
      list.hidden = active.folded.has(key);
      toggle.setAttribute('aria-expanded', !list.hidden);
    }, 'down');
    list.hidden = active.folded.has(key);
    toggle.setAttribute('aria-expanded', !list.hidden);
    toggle.disabled = !!active.pending;
    for (const child of children) list.append(renderTurn(child, depth + 1));
    branch.append(toggle, list);
    wrapper.append(branch);
  }
  return wrapper;
}

function renderTurn(turn, depth = 0) {
  const article = node('article', depth >= 4 ? 'deep' : '');
  article.id = 'turn-' + turn.id;
  if (turn.guide) {
    article.append($('welcome').content.cloneNode(true));
  } else {
    const user = node('div', 'user', turn.question);
    const byline = node('div', 'byline');
    byline.append(icon('logo'), node('strong', '', 'Codex'), node('span', 'muted', turn.model));
    article.append(user, byline);
    if (turn.activity?.length) {
      const log = node('details', 'activity');
      const n = turn.activity.length;
      log.append(node('summary', '', n + (n === 1 ? ' tool call' : ' tool calls')));
      for (const a of turn.activity) log.append(node('pre', '', (a.status || '') + '  ' + a.label));
      article.append(log);
    }
  }
  if (turn === active.pending) {
    const last = turn.activity.at(-1);
    article.append(node('div', 'thinking', last?.status === 'inProgress' ? last.label : 'Working…'));
  } else if (turn.error) {
    const error = node('div', 'error', turn.error);
    error.append(button('Edit and retry', '', () => {
      if (active.pending) return;
      clearTarget();
      if (turn.parent) {
        const parent = active.chat.turns.find(t => t.id === turn.parent.turn);
        const cards = $('turn-' + parent.id).querySelectorAll(':scope > .section > .card');
        selectSection(parent, turn.parent.section, cards[turn.parent.section]);
      }
      question.value = turn.question;
      resize();
      question.focus();
    }));
    article.append(error);
  } else {
    turn.sections.forEach((data, i) => article.append(section(turn, data, i, depth)));
  }
  return article;
}

function render() {
  document.title = active.chat.title + ' · ' + active.name + ' · Browdex';
  $('title').textContent = active.chat.title;
  $('actions').hidden = !active.chat.turns.length || active.chat.id === 'guide';
  $('actions').disabled = $('history').disabled = $('create').disabled = !!active.pending;
  sidebar();
  chatMenu();
  thread.replaceChildren();
  if (!active.chat.turns.length) {
    const empty = node('div', 'empty');
    empty.append(icon('logo'), node('h1', '', 'What would you like to explore?'));
    for (const text of ['Give me a tour of this project', 'How do I run the tests?', 'What MCP tools can I use?']) {
      empty.append(button(text, '', () => {
        question.value = text;
        resize();
        question.focus();
      }, 'chat'));
    }
    thread.append(empty);
  }
  for (const turn of active.chat.turns) if (!turn.parent) thread.append(renderTurn(turn));
  controls();
}

function resize() {
  question.style.height = 'auto';
  question.style.height = question.scrollHeight + 'px';
  controls();
}

function controls() {
  if (!active) return;
  const submit = $('submit');
  submit.disabled = !active.connected || (!active.pending && !question.value.trim());
  submit.setAttribute('aria-label', active.pending ? 'Stop' : 'Send');
  submit.querySelector('use').setAttribute('href', active.pending ? '#stop' : '#up');
  submit.type = active.pending ? 'button' : 'submit';
  $('servers').disabled = !active.connected;
  $('model').disabled = $('access').disabled = !!active.pending;
}

function send(data) { active.socket.send(JSON.stringify(data)); }

function ask(event) {
  event.preventDefault();
  const text = question.value.trim();
  if (!active || !text || active.pending || !active.connected) return;
  const message = {
    type: 'ask', question: text, history: contextFor(active.chat.turns, active.target),
    model: $('model').value || null, writable: $('access').value === 'write',
  };
  if (new Blob([JSON.stringify(message)]).size > 2 * 1024 * 1024) {
    notice('This thread exceeds 2 MB. Start a new chat or select a shorter branch.');
    return;
  }
  notice('');
  if (active.chat.id === 'guide' && !active.target) active.chat = {id: newId(), turns: []};
  if (!active.chat.turns.length) {
    const base = text.slice(0, 64);
    active.chat.title = base;
    let number = 2;
    while (active.chats.some(chat => chat.title === active.chat.title)) {
      active.chat.title = base + ' (' + number++ + ')';
    }
    active.chats.unshift(active.chat);
  }
  if (active.target) active.folded.delete(active.target.turn + ':' + active.target.section);
  active.pending = {id: newId(), parent: active.target, question: text, activity: []};
  active.chat.turns.push(active.pending);
  clearTarget();
  question.value = '';
  resize();
  render();
  $('turn-' + active.pending.id).scrollIntoView({block: 'nearest'});
  send(message);
}

function finish(p, answer, error) {
  if (!p.pending) return;
  const id = p.pending.id;
  if (active === p && p.requests.length) dialog.close();
  p.requests = [];
  p.pending.sections = answer?.sections;
  p.pending.error = error;
  p.pending = null;
  save(p);
  if (p !== active) {
    p.unread = true;
    p.jumpTo = id;
    sidebar();
    return;
  }
  render();
  $('turn-' + id).scrollIntoView({block: 'start'});
}

function modal(title, ...content) {
  dialog.querySelector('h2').textContent = title;
  details.replaceChildren(...content);
  if (!dialog.open) dialog.showModal();
}

function closeModal() {
  if (active?.requests.length) respond(false);
  else dialog.close();
}

function respond(allow, content = null) {
  const request = active.requests.shift();
  sidebar();
  send({type:'reply', id:request.id, allow, content});
  dialog.close();
  if (active.requests.length) review();
}

function field(form, label, spec, required) {
  const row = node('label', 'field', label);
  if (spec.description) row.append(node('small', '', spec.description));
  const choices = spec.items || spec;
  const options = choices.oneOf || choices.anyOf || choices.enum?.map((value, i) =>
    ({const: value, title: choices.enumNames?.[i] || value}));
  const input = node(options ? 'select' : 'input');
  if (options) {
    input.multiple = spec.type === 'array';
    if (!input.multiple) input.add(new Option('Choose…', ''));
    for (const option of options) input.add(new Option(option.title, option.const));
  } else if (spec.type === 'boolean') {
    input.type = 'checkbox';
  } else if (['number', 'integer'].includes(spec.type)) {
    input.type = 'number';
    input.step = spec.type === 'integer' ? 1 : 'any';
    if (spec.minimum != null) input.min = spec.minimum;
    if (spec.maximum != null) input.max = spec.maximum;
  } else {
    input.type = spec.secret ? 'password' : 'text';
    if (spec.minLength != null) input.minLength = spec.minLength;
    if (spec.maxLength != null) input.maxLength = spec.maxLength;
  }
  input.required = required && input.type !== 'checkbox';
  row.append(input);
  form.append(row);
  return () => {
    if (input.type === 'checkbox') return input.checked;
    if (input.multiple) return Array.from(input.selectedOptions, x => x.value);
    if (!input.value) return undefined;
    return input.type === 'number' ? input.valueAsNumber : input.value;
  };
}

function review() {
  const {method, params: p, changes} = active.requests[0];
  const form = node('form');
  const fields = new Map();
  const userInput = method === 'item/tool/requestUserInput';
  const mcp = method === 'mcpServer/elicitation/request';
  const title = userInput ? 'Codex has a question' : mcp ? 'Request from ' + p.serverName : 'Review ' + ({
    'item/permissions/requestApproval': 'permissions for this turn',
    'item/commandExecution/requestApproval': 'command',
    'item/fileChange/requestApproval': 'file changes',
  })[method];
  if (p.message || p.reason) form.append(node('p', '', p.message || p.reason));
  if (userInput) {
    for (const q of p.questions) {
      const spec = {secret: q.isSecret};
      if (q.options && !q.isOther) spec.enum = q.options.map(o => o.label);
      if (q.options) spec.description = q.options.map(o => o.label + ' — ' + o.description).join('\n');
      fields.set(q.id, field(form, q.question, spec, true));
    }
  } else if (mcp) {
    if (p.url) form.append(link(p.url, p.url));
    for (const [key, spec] of Object.entries(p.requestedSchema?.properties || {})) {
      fields.set(key, field(form, spec.title || key, spec, p.requestedSchema.required?.includes(key)));
    }
  } else {
    const {threadId, turnId, itemId, startedAtMs, reason, ...info} = p;
    for (const [name, value] of Object.entries(info)) {
      if (value != null) form.append(node('strong','',name), node('pre','', typeof value === 'string' ? value : JSON.stringify(value, null, 2)));
    }
    if (changes) {
      for (const change of changes) form.append(node('strong', '', change.path), node('pre', '', change.diff));
    } else if (p.itemId) {
      const item = active.pending?.activity.find(a => a.id === p.itemId);
      if (item && !p.command) form.append(node('pre','',item.label));
    }
  }
  const buttons = node('div', 'buttons');
  buttons.append(button('Decline', '', closeModal), node('button', 'solid', userInput ? 'Submit' : 'Allow'));
  form.append(buttons);
  form.onsubmit = event => {
    event.preventDefault();
    const content = Object.create(null);
    for (const [key, read] of fields) {
      const value = read();
      content[key] = userInput ? {answers: [value]} : value;
    }
    respond(true, p.mode === 'url' ? null : content);
  };
  modal(active.name + ' · ' + title, form);
  buttons.firstChild.focus();
}

function showServers(msg) {
  active.loadingServers = false;
  if (!dialog.open || active.requests.length || dialog.querySelector('h2').textContent !== 'MCP servers') return;
  details.replaceChildren();
  if (msg.error || !msg.servers.length) {
    details.append(node('p', '', msg.error || 'No MCP servers found. Configure a server in Codex, then restart Browdex.'));
    return;
  }
  details.append(node('p', '', 'Ask Codex to use a tool by name in your message.'));
  for (const server of msg.servers) {
    const group = node('details', 'server');
    const tools = server.tools || [];
    group.append(node('summary', '', server.name + ' · ' + tools.length + ' tools'));
    if (server.error) group.append(node('p', 'error', server.error));
    for (const name of tools) group.append(node('code', '', name));
    details.append(group);
  }
}

function displayModels() {
  $('model').length = 1;
  for (const m of active.models) $('model').add(new Option(m.name || m.id, m.id));
  $('model').value = active.model;
  if ($('model').selectedIndex < 0) $('model').selectedIndex = 0;
  $('model').onchange();
}

function statusBar() {
  const status = $('status');
  status.disabled = !active?.error && !directory.error;
  status.className = !status.disabled ? 'offline' : active?.connected ? 'online' : '';
  status.textContent = !status.disabled ? 'Reconnect' : active?.connected ? 'Codex connected' : 'Connecting';
  notice(directory.error || active?.error || '');
  controls();
  sidebar();
}

function receive(p, msg) {
  switch (msg.type) {
    case 'ready':
      p.connected = true;
      if (active === p) statusBar();
      break;
    case 'models':
      p.models = msg.models;
      if (active === p) displayModels();
      break;
    case 'started':
      p.pending.model = msg.model;
      break;
    case 'activity': {
      const item = p.pending.activity.find(a => a.id === msg.id);
      if (item) Object.assign(item, msg);
      else p.pending.activity.push(msg);
      if (p !== active) break;
      const current = $('turn-' + p.pending.id);
      const open = current.querySelector('details')?.open;
      const replacement = renderTurn(p.pending);
      replacement.querySelector('details').open = open || false;
      current.replaceWith(replacement);
      break;
    }
    case 'done': finish(p, msg.answer); break;
    case 'failed': finish(p, null, msg.message); break;
    case 'request':
      p.requests.push(msg);
      if (p === active && p.requests.length === 1) review();
      sidebar();
      break;
    case 'resolved': {
      const first = p.requests[0]?.id === msg.id;
      p.requests = p.requests.filter(r => r.id !== msg.id);
      if (first && active === p) {
        dialog.close();
        if (p.requests.length) review();
      }
      sidebar();
      break;
    }
    case 'servers':
      p.loadingServers = false;
      if (p === active) showServers(msg);
      break;
    case 'error': p.error = msg.message; break;
  }
}

function connect(p) {
  p.error = '';
  p.socket = new WebSocket('ws://' + location.host + '/session/' + p.id);
  p.socket.onmessage = event => receive(p, JSON.parse(event.data));
  p.socket.onclose = () => {
    p.connected = false;
    if (p === active && p.loadingServers) showServers({error: 'Disconnected'});
    p.loadingServers = false;
    p.error ||= 'Project connection lost. Reconnect to retry.';
    finish(p, null, p.error);
    if (active === p) statusBar();
    else sidebar();
  };
}

function watchProjects() {
  directory = new WebSocket('ws://' + location.host + '/projects');
  directory.onmessage = event => {
    const msg = JSON.parse(event.data);
    if (msg.type === 'error') {
      directory.error = msg.message;
      return;
    }
    port = msg.port;
    for (const project of msg.projects) {
      if (!projects.has(project.id)) projects.set(project.id, projectState(project));
    }
    if (!active) {
      const last = sessionStorage.getItem(lastProject);
      const selected = Array.from(projects.values()).find(p => p.path === last);
      switchProject(selected || projects.values().next().value);
    } else sidebar();
  };
  directory.onclose = () => {
    directory.error ||= 'Project list disconnected. Check that Browdex is running.';
    statusBar();
  };
}


$('composer').onsubmit = ask;
$('submit').onclick = event => {
  if (!active?.pending) return;
  event.preventDefault();
  send({type: 'stop'});
};
question.oninput = resize;
question.onkeydown = event => {
  if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) ask(event);
  if (event.key === 'Escape' && active) clearTarget();
};
for (const id of ['model','access']) {
  const select = $(id);
  select.onchange = () => select.parentElement.querySelector('span').textContent = select.selectedOptions[0].text;
}
$('clear-focus').onclick = () => { clearTarget(); question.focus(); };
$('create').onclick = newChat;
$('search-projects').oninput = sidebar;
$('toggle').onclick = () => document.body.classList.toggle(mobile.matches ? 'show-nav' : 'hide-nav');
$('shade').onclick = $('close-nav').onclick = () => document.body.classList.remove('show-nav');
$('status').onclick = () => {
  if (directory.error) watchProjects();
  if (active?.error) connect(active);
  statusBar();
};
$('history').onclick = () => {
  const box = $('history').getBoundingClientRect();
  $('history-menu').style.left = Math.max(8, Math.min(box.left, innerWidth - 342)) + 'px';
};
$('add-project').onclick = () => {
  const command = 'browdex' + (!port || port === 7878 ? '' : ' --port ' + port);
  modal('Add a project',
    node('p', '', 'On the computer running Browdex, open a terminal in the project folder and run'),
    node('pre', '', command),
    node('p', '', 'The folder will appear here automatically. You can also pass one or more folder paths to this command.'));
};
$('servers').onclick = () => {
  modal('MCP servers', node('p', '', 'Checking configured servers…'));
  if (!active.loadingServers) send({type:'servers'});
  active.loadingServers = true;
};
$('settings').onclick = () => {
  const reset = button('Clear history', 'danger', () => {
    if (!confirm('Clear all chats in this tab for this workspace?')) return;
    sessionStorage.removeItem(active.storageKey);
    active.chats = [structuredClone(guide)];
    dialog.close();
    openChat(active.chats[0]);
  });
  reset.disabled = !!active.pending || !active.storageKey;
  modal('Settings',
    node('strong', '', 'Workspace'), node('pre', '', active.path),
    node('strong', '', 'Command sandbox'),
    node('p', '', 'Choose Read only or Workspace write below your message. MCP tools have separate permissions and can make changes in either mode.'),
    node('strong', '', 'Chat history'),
    node('p', '', 'Chats are stored in this browser tab for this workspace. Reloading keeps them. Closing the tab normally clears them.'),
    reset);
};
$('actions').onclick = () => {
  const box = $('actions').getBoundingClientRect();
  $('chat-menu').style.left = Math.min(box.left, innerWidth - 180) + 'px';
};
$('rename').onclick = () => {
  $('chat-menu').hidePopover();
  const title = prompt('Rename chat', active.chat.title)?.trim();
  if (title) {
    active.chat.title = title;
    $('title').textContent = title;
    document.title = title + ' · ' + active.name + ' · Browdex';
    chatMenu();
    save();
  }
};
$('delete').onclick = () => {
  $('chat-menu').hidePopover();
  if (!confirm('Delete this chat and all its replies?')) return;
  active.chats = active.chats.filter(c => c !== active.chat);
  openChat(active.chats[0]);
};
dialog.querySelector('button').onclick = closeModal;
dialog.oncancel = event => { event.preventDefault(); closeModal(); };
if (!navigator.platform.includes('Mac')) $('create').querySelector('kbd').textContent = 'Ctrl K';
document.onkeydown = event => {
  if (dialog.open) return;
  if (event.key === 'Escape') document.body.classList.remove('show-nav');
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
    event.preventDefault();
    newChat();
  }
};
watchProjects();
