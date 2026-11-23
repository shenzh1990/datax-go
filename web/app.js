const main = document.querySelector('#main');
const editor = document.querySelector('#editor');
const notice = document.querySelector('#notification');
const refreshButton = document.querySelector('#refresh');
const shell = document.querySelector('#shell');
const sidebar = document.querySelector('.sidebar');
const topbar = document.querySelector('.topbar');
const accessNav = document.querySelector('#access-nav');
const pages = {
  overview: ['运行概览', '查看数据库同步任务与执行情况。'],
  sources: ['数据源', '管理源库和目标库的连接信息。'],
  jobs: ['同步任务', '配置源表到目标表的同步规则和运行计划。'],
  runs: ['执行记录', '查看运行状态、耗时和执行日志。'],
  users: ['用户管理', '管理登录账号、所属机构和角色。'],
  roles: ['角色管理', '维护可分配给用户的角色。'],
  organizations: ['机构管理', '设置机构及其上下级关系。'],
  permissions: ['权限管理', '查看功能权限，并为角色配置访问权。'],
};
const accessPages = ['users', 'roles', 'organizations', 'permissions'];
const createAccess = { users: '新增用户', roles: '新建角色', organizations: '新建机构' };
const syncPages = ['overview', 'sources', 'jobs', 'runs'];
const kinds = {
  postgresql: ['PostgreSQL', 'jdbc:postgresql://localhost:5432/database'],
  mysql: ['MySQL', 'jdbc:mysql://localhost:3306/database'],
  oracle: ['Oracle', 'jdbc:oracle:thin:@//localhost:1521/FREEPDB1'],
};
const statuses = { running: '运行中', stopping: '停止中', success: '成功', failed: '失败', stopped: '已停止' };
const formatNumber = new Intl.NumberFormat('zh-CN');
const formatDate = new Intl.DateTimeFormat('zh-CN', {
  month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false,
});
const formatFullDate = new Intl.DateTimeFormat('zh-CN', {
  year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false,
});
const formatDay = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit' });
let snapshot;
let accessState;
let session;
let authVersion = 0;
let workspaceError = '';
let overviewDay = dateKey(new Date());
let loading;
let logTimer;
let noticeTimer;
const filters = Object.fromEntries(Object.keys(pages).map((page) => [page, { search: '', status: '' }]));

function can(permission) {
  return session?.permissions?.includes(permission) ?? false;
}

function escape(value = '') {
  return String(value ?? '').replace(/[&<>"']/g, (char) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[char]);
}

function currentPage() {
  const hash = location.hash.slice(1);
  if (Object.hasOwn(pages, hash) && can(`${hash}.view`)) return hash;
  return Object.keys(pages).find((page) => can(`${page}.view`));
}

function icon(name) {
  return `<span class="icon icon-${name}" aria-hidden="true"></span>`;
}

function action(label, name, id = '', variant = 'link') {
  return `<button type="button" class="button ${variant}" data-action="${name}" data-id="${escape(id)}">${escape(label)}</button>`;
}

function pageLink(label, target, className = '') {
  return `<a class="${className}" href="#${target}">${escape(label)}</a>`;
}

function find(list, id) {
  return snapshot?.[list]?.find((item) => String(item.id) === String(id));
}

function date(value, full = false) {
  if (!value || Number.isNaN(new Date(value).getTime())) return '—';
  return `<time datetime="${escape(value)}">${(full ? formatFullDate : formatDate).format(new Date(value))}</time>`;
}

function duration(start, end) {
  if (!start || !end) return '—';
  const seconds = Math.max(0, Math.floor((new Date(end) - new Date(start)) / 1000));
  if (!Number.isFinite(seconds)) return '—';
  if (seconds < 60) return `${seconds} 秒`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)} 分 ${seconds % 60} 秒`;
  return `${Math.floor(seconds / 3600)} 小时 ${Math.floor(seconds / 60) % 60} 分`;
}

function status(value) {
  return `<span class="tag status ${escape(value)}">${escape(statuses[value] ?? value)}</span>`;
}

function notify(message, error = false) {
  clearTimeout(noticeTimer);
  notice.textContent = message;
  notice.dataset.error = String(error);
  notice.hidden = false;
  noticeTimer = setTimeout(() => { notice.hidden = true; }, 4000);
}

async function api(path, method = 'GET', data, headers = {}) {
  const version = authVersion;
  if (method !== 'GET') headers['Content-Type'] = 'application/json';
  const response = await fetch(`/api/${path}`, { method, headers, body: data === undefined ? undefined : JSON.stringify(data), cache: 'no-store' });
  const result = await response.json().catch(() => null);
  if (!response.ok) {
    if (response.status === 401 && version === authVersion && !path.startsWith('auth/')) invalidateSession();
    throw new Error(result?.error || `请求失败（${response.status}）`);
  }
  return result;
}

function invalidateSession() {
  authVersion++;
  session = { setupRequired: false, user: null, permissions: [] };
  snapshot = undefined;
  accessState = undefined;
  workspaceError = '';
  if (editor.open) editor.close();
  render();
}

async function refresh(showNotice = false) {
  if (loading) return loading;
  if (showNotice) refreshButton.disabled = true;
  const version = authVersion;
  loading = (async () => {
    try {
      const identity = await api('auth/session');
      if (version !== authVersion) return;
      const identityChanged = JSON.stringify(session) !== JSON.stringify(identity);
      if (session?.user && !identity.user) {
        invalidateSession();
        return;
      }
      session = identity;
      if (!identity.user) {
        if (identityChanged || workspaceError) {
          workspaceError = '';
          render();
        }
        return;
      }
      if (identityChanged) {
        if (editor.open) editor.close();
        snapshot = undefined;
        accessState = undefined;
        render();
      }
      const page = currentPage();
      const [state, access] = await Promise.all([
        syncPages.some((page) => can(`${page}.view`)) ? api('state') : Promise.resolve(undefined),
        accessPages.includes(page) ? api('access/state') : Promise.resolve(accessState),
      ]);
      if (version !== authVersion) return;
      const day = dateKey(new Date());
      const changed = identityChanged || day !== overviewDay || JSON.stringify(state) !== JSON.stringify(snapshot)
        || JSON.stringify(access) !== JSON.stringify(accessState) || workspaceError;
      overviewDay = day;
      snapshot = state;
      accessState = access;
      workspaceError = '';
      if (changed) render();
      if (showNotice) notify('已刷新');
    } catch (error) {
      if (version !== authVersion) return;
      const changed = workspaceError !== error.message;
      workspaceError = error.message;
      if (changed) render();
      if (showNotice) notify(error.message, true);
    } finally {
      refreshButton.disabled = false;
      loading = undefined;
    }
  })();
  return loading;
}

function dateKey(value) {
  const day = new Date(value);
  return `${day.getFullYear()}-${day.getMonth() + 1}-${day.getDate()}`;
}

function chart(runs) {
  const days = Array.from({ length: 7 }, (_, index) => {
    const day = new Date();
    day.setDate(day.getDate() - 6 + index);
    return { day, count: 0 };
  });
  const index = new Map(days.map((entry) => [dateKey(entry.day), entry]));
  for (const run of runs) {
    const entry = index.get(dateKey(run.startedAt));
    if (entry) entry.count++;
  }
  const peak = Math.max(...days.map(({ count }) => count));
  const scale = Math.max(2, Math.ceil(peak / 2) * 2);
  const label = days.map(({ day, count }) => `${formatDay.format(day)} ${count} 次`).join('，');
  return `<div class="chart" role="img" aria-label="过去七天的运行次数。${escape(label)}">
    <div class="chart-axis" aria-hidden="true"><span>${scale}</span><span>${scale / 2}</span><span>0</span></div>
    <div class="chart-content" aria-hidden="true"><div class="chart-grid"></div>
      ${days.map(({ day, count }) => `<div class="chart-column" title="${formatDay.format(day)} · ${count} 次"><div class="chart-track"><span class="chart-bar" data-height="${count / scale * 100}"></span></div><span class="chart-day">${formatDay.format(day)}</span></div>`).join('')}
      ${peak === 0 ? '<p class="chart-empty">近 7 天暂无执行</p>' : ''}
    </div></div>`;
}

function metric(label, value, unit, name) {
  return `<article class="metric"><p class="metric-label">${label}</p><span class="metric-icon">${icon(name)}</span><strong>${value}</strong><span class="metric-unit">${unit}</span></article>`;
}

function overview() {
  const { sourceCount, jobCount, activity } = snapshot.overview ?? {
    sourceCount: snapshot.sources.length, jobCount: snapshot.jobs.length, activity: snapshot.runs,
  };
  const today = activity.filter(({ startedAt }) => dateKey(startedAt) === dateKey(new Date()));
  const completed = today.filter(({ status }) => status === 'success' || status === 'failed');
  const rate = completed.length ? Math.round(completed.filter(({ status }) => status === 'success').length / completed.length * 100) : '—';
  const process = [
    ['sources', 'database', '连接数据源', '配置源库和目标库', '查看数据源 →'],
    ['jobs', 'jobs', '构建同步任务', '选择表、字段和运行频率', '查看任务 →'],
    ['runs', 'runs', '检查执行结果', '查看进度与日志', '查看记录 →'],
  ].filter(([page]) => can(`${page}.view`));
  return `<section class="metrics" aria-label="工作区指标">
      ${metric('已配置数据源', formatNumber.format(sourceCount), '个', 'database')}
      ${metric('同步任务', formatNumber.format(jobCount), '个', 'jobs')}
      ${metric('今日执行', formatNumber.format(today.length), '次', 'runs')}
      ${metric('今日成功率', rate, completed.length ? '%' : '', 'check')}
    </section>
    <div class="overview-grid${process.length ? '' : ' full-width'}">
      <section class="panel" aria-labelledby="activity-title"><header class="panel-head"><h2 id="activity-title">执行趋势</h2><span class="panel-subtitle">近 7 天 · 次 / 日</span></header>${chart(activity)}</section>
      ${process.length ? `<section class="panel" aria-labelledby="setup-title"><header class="panel-head"><h2 id="setup-title">同步流程</h2></header>
        <ul class="setup">${process.map(([page, symbol, title, hint, link]) => `<li><span class="setup-icon">${icon(symbol)}</span><span><strong>${title}</strong><small>${hint}</small></span>${pageLink(link, page)}</li>`).join('')}</ul>
      </section>` : ''}
    </div>
    <section class="panel" aria-labelledby="recent-title"><header class="panel-head"><h2 id="recent-title">最近执行</h2>${can('runs.view') ? pageLink('全部记录 →', 'runs') : ''}</header>${runTable(activity.slice(0, 5), false)}</section>`;
}

function empty(title, explanation, iconName) {
  return `<div class="empty"><span class="empty-mark">${icon(iconName)}</span><h3>${title}</h3><p>${explanation}</p></div>`;
}

function table(headers, rows) {
  return `<div class="table-wrap" role="region" aria-label="数据表格" tabindex="0"><table><thead><tr>${headers.map((header) => `<th scope="col">${header}</th>`).join('')}</tr></thead><tbody>${rows.join('')}</tbody></table></div>`;
}

function matches(search, ...fields) {
  return fields.some((field) => String(field ?? '').toLowerCase().includes(search.trim().toLowerCase()));
}

function sourceTable(sources) {
  if (!sources.length) return empty('暂无数据源', can('sources.manage') ? '新增数据源后即可配置任务。' : '已配置的数据源会显示在这里。', 'database');
  const rows = sources.map(({ id, name, kind, jdbcUrl, username, updatedAt }) => `<tr>
      <td><strong>${escape(name)}</strong><span class="subline">${escape(username)}</span></td>
      <td><span class="tag">${escape(kinds[kind]?.[0] ?? kind)}</span></td>
      <td><code>${escape(jdbcUrl)}</code></td><td>${date(updatedAt)}</td>
      <td><div class="cell-actions">${can('sources.manage') ? `${action('测试', 'test-source', id)}${action('编辑', 'edit-source', id)}${action('删除', 'delete-source', id, 'link danger')}` : '—'}</div></td></tr>`);
  return table(['数据源', '数据库', '连接地址', '更新时间', '操作'], rows);
}

function jobTable(jobs) {
  if (!jobs.length) return empty('暂无同步任务', '配置数据源后可新建同步任务。', 'jobs');
  const rows = jobs.map((job) => {
    const { id, name, sourceId, targetId, sourceTable, querySql, targetTable, intervalMinutes, enabled, nextRunAt } = job;
    const running = snapshot.runs.find((run) => run.jobId === id && (run.status === 'running' || run.status === 'stopping'));
    const source = find('sources', sourceId);
    const target = find('sources', targetId);
    const runAction = running && can('runs.view') ? action('查看运行', 'log', running.id) : !running && can('jobs.run') ? action('运行', 'run', id) : '';
    const actions = can('jobs.manage') ? `${action('编辑', 'edit-job', id)}${intervalMinutes ? action(enabled ? '暂停计划' : '启用计划', 'toggle-schedule', id) : ''}${action('删除', 'delete-job', id, 'link danger')}` : '';
    return `<tr><td><strong>${escape(name)}</strong></td>
      <td>${escape(source?.name ?? '—')} <span class="mono" aria-hidden="true">→</span> ${escape(target?.name ?? '—')}<span class="subline mono">${escape(querySql ? '自定义查询' : sourceTable)} → ${escape(targetTable)}</span></td>
      <td>${intervalMinutes ? `<span class="tag ${enabled ? 'success' : ''}">${enabled ? '已启用' : '已暂停'}</span><span class="subline">每 ${formatNumber.format(intervalMinutes)} 分钟</span>` : '<span class="tag">手动</span>'}</td>
      <td>${date(nextRunAt)}</td>
      <td><div class="cell-actions">${runAction}${action('JSON', 'job-json', id)}${actions}</div></td></tr>`;
  });
  return table(['任务', '同步方向', '运行计划', '下次执行', '操作'], rows);
}

function runTable(runs, showEmpty = true) {
  if (!runs.length && showEmpty) return empty('暂无执行记录', '手动或定时执行任务后，执行记录会显示在这里。', 'runs');
  const canSeeLogs = can('runs.view');
  const rows = runs.map(({ id, jobName, status: state, trigger, startedAt, finishedAt }) => `<tr><td><strong>${escape(jobName)}</strong></td><td>${status(state)}</td>
    <td>${trigger === 'scheduled' ? '定时' : '手动'}</td><td>${date(startedAt)}</td><td>${duration(startedAt, finishedAt)}</td>
    ${canSeeLogs ? `<td><div class="cell-actions">${action('日志', 'log', id)}${state === 'running' && can('runs.stop') ? action('停止', 'stop', id, 'link danger') : ''}</div></td>` : ''}</tr>`);
  if (!rows.length) rows.push(`<tr><td class="empty-cell" colspan="${canSeeLogs ? 6 : 5}"><h3>暂无执行记录</h3><p>运行任务后可在此查看执行状态。</p></td></tr>`);
  return table(['任务', '状态', '触发方式', '开始时间', '耗时', ...(canSeeLogs ? ['操作'] : [])], rows);
}

function filteredRows(page) {
  if (accessPages.includes(page)) return accessRows(page);
  const filter = filters[page];
  const all = snapshot[page];
  const items = all.filter((item) => {
    if (page === 'sources') return matches(filter.search, item.name, item.kind, item.jdbcUrl);
    if (page === 'jobs') return matches(filter.search, item.name, item.sourceTable, item.targetTable);
    return (!filter.status || filter.status === item.status) && matches(filter.search, item.jobName);
  });
  const tableFor = { sources: sourceTable, jobs: jobTable, runs: runTable }[page];
  const rows = !items.length && all.length
    ? empty('没有匹配结果', '试试其他搜索词或筛选条件。', 'overview')
    : tableFor(items);
  return { items, rows };
}

function listPage(page) {
  const filter = filters[page];
  const { items, rows } = filteredRows(page);
  return `<section class="panel" aria-label="${pages[page][0]}">
    <div class="toolbar"><div class="filters">
      <input type="search" name="search" aria-label="搜索${pages[page][0]}" value="${escape(filter.search)}" placeholder="${accessPages.includes(page) ? '按名称搜索…' : `搜索${page === 'sources' ? '数据源' : '任务'}…`}">
      ${page === 'runs' ? `<select name="status" aria-label="执行状态"><option value="">全部状态</option>${Object.entries(statuses).map(([key, label]) => `<option value="${key}" ${key === filter.status ? 'selected' : ''}>${label}</option>`).join('')}</select>` : ''}
    </div><p class="count">共 ${formatNumber.format(items.length)} 条</p></div>
    <div id="rows">${rows}</div></section>`;
}

function accessItem(list, id) {
  return accessState?.[list]?.find((item) => String(item.id) === String(id));
}

function accessRowActions(page, item) {
  const editable = can(`${page}.manage`) && !item.builtin;
  let buttons = editable ? action('编辑', 'edit-access', `${page}/${item.id}`) : '';
  if (page === 'roles' && !item.builtin && can('permissions.manage')) buttons += action('配置权限', 'edit-permissions', item.id);
  if (editable && (page !== 'users' || item.id !== session.user.id)) buttons += action('删除', 'delete-access', `${page}/${item.id}`, 'link danger');
  return `<td><div class="cell-actions">${buttons || '—'}</div></td>`;
}

function accessRows(page) {
  const search = filters[page].search;
  const all = accessState[page] ?? [];
  const items = all.filter((item) => matches(search, item.name, item.username, item.description));
  const rows = items.map((item) => {
    const name = `<strong>${escape(item.name)}</strong>`;
    if (page === 'users') {
      const roles = item.roleIds.map((id) => accessItem('roles', id)?.name).filter(Boolean);
      return `<tr><td>${name}<span class="subline mono">${escape(item.username)}</span></td>
        <td>${escape(accessItem('organizations', item.orgId)?.name ?? '—')}</td>
        <td>${roles.map((role) => `<span class="tag access-role">${escape(role)}</span>`).join('') || '—'}</td>
        <td><span class="tag${item.enabled ? ' success' : ''}">${item.enabled ? '已启用' : '已停用'}</span></td>${accessRowActions(page, item)}</tr>`;
    }
    if (page === 'roles') {
      return `<tr><td>${name}${item.builtin ? '<span class="tag access-role">内置</span>' : ''}</td>
        <td>${escape(item.description || '—')}</td><td>${item.permissions.length} 项</td>${accessRowActions(page, item)}</tr>`;
    }
    return `<tr><td>${name}</td><td>${escape(accessItem('organizations', item.parentId)?.name ?? '—')}</td>
      <td>${escape(item.description || '—')}</td>${accessRowActions(page, item)}</tr>`;
  });
  const headers = {
    users: ['用户', '所属机构', '角色', '状态', '操作'],
    roles: ['角色', '说明', '权限', '操作'],
    organizations: ['机构名称', '上级机构', '说明', '操作'],
  }[page];
  const names = { users: '用户', roles: '角色', organizations: '机构' };
  const rowsMarkup = rows.length ? table(headers, rows) : all.length
    ? empty('没有匹配结果', '试试其他搜索词。', page)
    : empty(`暂无${names[page]}`, can(`${page}.manage`) ? `可在页面上方${createAccess[page]}。` : `已有${names[page]}会显示在这里。`, page);
  return { items, rows: rowsMarkup };
}

function permissionGroups(permissions) {
  const groups = new Map();
  for (const permission of permissions) {
    if (!groups.has(permission.group)) groups.set(permission.group, []);
    groups.get(permission.group).push(permission);
  }
  return groups;
}

function permissionOptions(permissions, selected) {
  const groups = permissionGroups(permissions);
  return [...groups].map(([group, options]) => `<fieldset class="fieldset permission-group"><legend>${escape(group)}</legend>
    ${options.map(({ id, name, description }) => `<label class="permission-option"><input type="checkbox" name="permission" value="${escape(id)}" aria-label="${escape(name)}" ${description ? `aria-describedby="permission-hint-${escape(id)}"` : ''} ${selected.includes(id) ? 'checked' : ''}><span><strong>${escape(name)}</strong>${description ? `<small id="permission-hint-${escape(id)}">${escape(description)}</small>` : ''}</span></label>`).join('')}
  </fieldset>`).join('');
}

function permissionsPage() {
  const permissions = accessState.permissions ?? [];
  if (!permissions.length) return `<section class="panel">${empty('暂无权限项', '权限项会显示在这里。', 'permissions')}</section>`;
  const roles = accessState.roles ?? [];
  const canAssign = can('permissions.manage');
  const roleRows = roles.map(({ id, name, description, permissions, builtin }) => `<tr>
    <td><strong>${escape(name)}</strong>${description ? `<span class="subline">${escape(description)}</span>` : ''}</td>
    <td>${permissions.length} 项</td>
    <td><div class="cell-actions">${action(canAssign && !builtin ? '配置权限' : '查看权限', 'edit-permissions', id)}</div></td></tr>`);
  const groups = permissionGroups(permissions);
  const catalog = [...groups].map(([group, options]) => `<section class="permission-catalog-group"><h3>${escape(group)}</h3><ul>
    ${options.map(({ id, name, description }) => `<li><strong>${escape(name)}</strong><code>${escape(id)}</code>${description ? `<span>${escape(description)}</span>` : ''}</li>`).join('')}
  </ul></section>`).join('');
  return `<div class="access-grid">
    <section class="panel" aria-labelledby="role-grants-title"><header class="panel-head"><h2 id="role-grants-title">角色授权</h2></header>
      ${roleRows.length ? table(['角色', '已分配', '操作'], roleRows) : empty('暂无角色', can('roles.manage') ? '新建角色后即可分配权限。' : '已有角色会显示在这里。', 'roles')}
    </section>
    <section class="panel" aria-labelledby="permission-catalog-title"><header class="panel-head"><h2 id="permission-catalog-title">权限目录</h2><span class="panel-subtitle">${permissions.length} 项</span></header>
      <div class="permission-catalog">${catalog}</div></section>
  </div>`;
}

function render() {
  const signedIn = Boolean(session?.user);
  shell.classList.toggle('signed-out', !signedIn);
  sidebar.hidden = !signedIn;
  topbar.hidden = !signedIn;
  if (!signedIn) {
    renderSignIn();
    return;
  }
  const page = currentPage();
  document.querySelector('#account-name').textContent = session.user.name || session.user.username;
  accessNav.hidden = !accessPages.some((page) => can(`${page}.view`));
  if (page && location.hash !== `#${page}`) history.replaceState(null, '', `#${page}`);
  const [title, description] = pages[page] ?? ['工作台', '当前账号尚未分配可查看的页面。'];
  document.title = `${title} · 数据中台`;
  document.querySelector('#current-page').textContent = title;
  for (const link of document.querySelectorAll('[data-page]')) {
    link.hidden = !can(`${link.dataset.page}.view`);
    if (link.dataset.page === page) link.setAttribute('aria-current', 'page');
    else link.removeAttribute('aria-current');
  }
  let create = '';
  if (snapshot && can('sources.manage') && (page === 'sources' || page === 'overview' && can('sources.view') && snapshot.sources.length === 0)) create = action('+ 新增数据源', 'add-source', '', '');
  if (snapshot && can('jobs.manage') && (page === 'jobs' || page === 'overview' && can('jobs.view') && snapshot.sources.length > 0)) create = action('+ 新建任务', 'add-job', '', '');
  if (accessState && createAccess[page] && can(`${page}.manage`)) create = action(`+ ${createAccess[page]}`, 'add-access', page, '');
  const error = workspaceError ? `<div class="panel workspace-error" role="alert">读取工作区失败。${escape(workspaceError)}</div>` : '';
  const ready = accessPages.includes(page) ? accessState : snapshot;
  let content = '';
  if (!page) content = `<section class="panel">${empty('暂无可访问的页面', '请联系管理员分配角色。', 'permissions')}</section>`;
  else if (ready) content = page === 'overview' ? overview() : page === 'permissions' ? permissionsPage() : listPage(page);
  else if (!error) content = '<div class="panel loading" role="status">正在读取工作区…</div>';
  const active = document.activeElement;
  const filterName = main.contains(active) && active.matches('.filters [name]') ? active.name : null;
  const actionName = main.contains(active) ? active.dataset.action : null;
  const actionId = actionName ? active.dataset.id : null;
  main.setAttribute('aria-busy', String(Boolean(page && !ready && !error)));
  main.innerHTML = `<section class="page-head"><div><h1>${title}</h1><p>${description}</p></div>${create}</section>${error}<div>${content}</div>`;
  for (const bar of main.querySelectorAll('.chart-bar')) bar.style.setProperty('--bar', `${bar.dataset.height}%`);
  if (filterName) main.querySelector(`.filters [name="${filterName}"]`)?.focus({ preventScroll: true });
  if (actionName) [...main.querySelectorAll('[data-action]')].find((button) => button.dataset.action === actionName && button.dataset.id === actionId)?.focus({ preventScroll: true });
}

function renderSignIn() {
  const setup = session?.setupRequired;
  const title = setup ? '创建管理员' : '登录数据中台';
  document.title = session ? `${title} · 数据中台` : '数据中台';
  main.setAttribute('aria-busy', String(!session && !workspaceError));
  const content = session
    ? `<h1>${title}</h1><p>${setup ? '首次使用，请设置管理员账号。' : '使用管理员分配的账号和密码。'}</p>
      <form id="auth-form" class="form-grid" data-setup="${Boolean(setup)}">
        ${field('用户名', input('username', '', 'required minlength="3" maxlength="64" autocomplete="username" autocapitalize="none" spellcheck="false"'), setup ? '3–64 位字母、数字、点、下划线或连字符。' : '', true)}
        ${setup ? field('显示名称', input('name', '', 'maxlength="120" autocomplete="name"'), '选填', true) : ''}
        ${field('密码', input('password', '', `type="password" required autocomplete="${setup ? 'new-password' : 'current-password'}"`), setup ? '12–128 个字符。' : '', true)}
        <p class="inline-error full" role="alert" hidden></p><button type="submit" class="button full">${setup ? '创建管理员并登录' : '登录'}</button>
      </form>`
    : workspaceError ? `<h1>无法连接工作区</h1><p role="alert">${escape(workspaceError)}</p>${action('重试', 'retry-auth', '', '')}`
      : '<p role="status">正在连接工作区…</p>';
  main.innerHTML = `<div class="auth-wrap"><section class="auth-card panel"><div class="auth-brand"><span class="brand-mark" aria-hidden="true"></span><strong>数据中台</strong></div>${content}</section></div>`;
}

function renderRows(input) {
  if (!input.closest('.filters')) return;
  const page = currentPage();
  filters[page][input.name] = input.value;
  const { items, rows } = filteredRows(page);
  main.querySelector('#rows').innerHTML = rows;
  main.querySelector('.count').textContent = `共 ${formatNumber.format(items.length)} 条`;
}

function dialog(title, content, wide = false) {
  clearTimeout(logTimer);
  editor.classList.toggle('wide', wide);
  editor.innerHTML = `<header class="dialog-head"><h2 id="editor-title">${escape(title)}</h2><button type="button" class="button secondary small close-button" data-action="close" aria-label="关闭">×</button></header><div class="dialog-inner">${content}</div>`;
  if (!editor.open) editor.showModal();
  editor.scrollTop = 0;
  (editor.querySelector('[autofocus]') ?? editor.querySelector('[data-action="close"]')).focus();
}

function inlineError(container, message = '') {
  const error = container.querySelector('.inline-error');
  error.hidden = !message;
  error.textContent = message;
}

function field(label, control, details = '', full = false) {
  const name = / name="([^"]+)"/.exec(control)?.[1];
  const labelled = control.replace(/^(<\w+)/, `$1 id="field-${name}"${details ? ` aria-describedby="hint-${name}"` : ''}`);
  return `<div class="field${full ? ' full' : ''}"><label for="field-${name}">${label}</label>${labelled}${details ? `<small id="hint-${name}">${details}</small>` : ''}</div>`;
}

function input(name, value, attributes = '') {
  return `<input name="${name}" value="${escape(value)}" ${attributes}>`;
}

function select(name, options, current, attributes = '') {
  return `<select name="${name}" ${attributes}>${options.map(([value, label]) => `<option value="${escape(value)}" ${String(value) === String(current) ? 'selected' : ''}>${escape(label)}</option>`).join('')}</select>`;
}

function textarea(name, value, attributes = '') {
  return `<textarea name="${name}" ${attributes}>${escape(value)}</textarea>`;
}

function cancelButton() { return action('取消', 'close', '', 'secondary'); }

function accessForm(page, item) {
  const current = item ?? {};
  const nouns = { users: '用户', roles: '角色', organizations: '机构' };
  const self = page === 'users' && current.id === session.user.id;
  let fields = field(page === 'users' ? '显示名称' : '名称', input('name', current.name, 'required maxlength="120" autofocus'), '', true);
  if (page === 'users') {
    const organizations = [['', '未分配'], ...(accessState.organizations ?? []).map(({ id, name }) => [id, name])];
    const roles = accessState.roles ?? [];
    fields += `${field('用户名', input('username', current.username, 'required minlength="3" maxlength="64" autocomplete="off" autocapitalize="none" spellcheck="false"'), '3–64 位字母、数字、点、下划线或连字符。', true)}
      ${field(item ? '新密码' : '初始密码', input('password', '', `type="password" autocomplete="new-password" ${item ? '' : 'required'}`), item ? '填写 12–128 个字符。留空可保留现有密码。' : '12–128 个字符。', true)}
      ${field('所属机构', select('orgId', organizations, current.orgId), '', true)}
      ${roles.length ? `<fieldset class="fieldset full"><legend>角色</legend><div class="role-options">${roles.map(({ id, name }) => `<label class="permission-option"><input type="checkbox" name="roleId" value="${id}" ${current.roleIds?.includes(id) ? 'checked' : ''}><span>${escape(name)}</span></label>`).join('')}</div></fieldset>` : ''}
      <label class="check-field full"><input type="checkbox" name="enabled" ${current.enabled !== false ? 'checked' : ''} ${self ? 'disabled' : ''}>启用账号</label>`;
  } else {
    if (page === 'organizations') {
      const organizations = accessState.organizations ?? [];
      const excluded = new Set(item ? [item.id] : []);
      let previousSize;
      do {
        previousSize = excluded.size;
        for (const { id, parentId } of organizations) if (excluded.has(parentId)) excluded.add(id);
      } while (excluded.size !== previousSize);
      const parents = [['', '无（顶级机构）'], ...organizations.filter(({ id }) => !excluded.has(id)).map(({ id, name }) => [id, name])];
      fields += field('上级机构', select('parentId', parents, current.parentId), '', true);
    }
    fields += field('说明', textarea('description', current.description, 'rows="3"'), '选填，最多 1000 个字符。', true);
  }
  dialog(item ? `编辑${nouns[page]}` : createAccess[page], `<form id="access-form" class="form-grid" data-list="${page}" data-id="${current.id ?? ''}">
    ${fields}<p class="inline-error full" role="alert" hidden></p>
    <div class="dialog-actions full">${cancelButton()}<button class="button" type="submit">保存${nouns[page]}</button></div>
  </form>`);
}

function permissionForm(role) {
  const permissions = accessState.permissions ?? [];
  const editable = can('permissions.manage') && !role.builtin;
  const form = `<form id="grant-form" data-id="${role.id}">
    ${role.builtin ? '<p class="dialog-caption">内置角色的权限由系统设置。</p>' : ''}
    <fieldset class="fieldset permission-editor" ${editable ? '' : 'disabled'}><legend>功能权限</legend>
      <div class="permission-options">${permissionOptions(permissions, role.permissions)}</div></fieldset>
    <p class="inline-error" role="alert" hidden></p>
    <div class="dialog-actions">${editable ? `${cancelButton()}<button class="button" type="submit">保存权限</button>` : action('关闭', 'close', '', 'secondary')}</div>
  </form>`;
  dialog(`${editable ? '配置权限' : '查看权限'} · ${role.name}`, form, true);
}

function accessPayload(form) {
  const values = new FormData(form);
  const page = form.dataset.list;
  const data = { name: values.get('name').trim() };
  if (page === 'users') {
    data.username = values.get('username').trim();
    data.orgId = Number(values.get('orgId')) || null;
    data.roleIds = values.getAll('roleId').map(Number);
    data.enabled = form.elements.enabled.checked;
    if (values.get('password')) data.password = values.get('password');
  } else {
    data.description = values.get('description').trim();
    if (page === 'organizations') data.parentId = Number(values.get('parentId')) || null;
  }
  return data;
}

function sourceForm(source) {
  const current = source ?? {};
  const type = current.kind ?? 'postgresql';
  dialog(source ? '编辑数据源' : '新增数据源', `<form id="source-form" class="form-grid" data-id="${current.id ?? ''}">
    ${field('名称', input('name', current.name, 'required maxlength="120" autofocus'))}
    ${field('数据库类型', select('kind', Object.entries(kinds).map(([key, value]) => [key, value[0]]), type))}
    ${field('JDBC 连接地址', input('jdbcUrl', current.jdbcUrl, `required maxlength="1024" spellcheck="false" placeholder="${kinds[type][1]}"`), `<span id="jdbc-example">${kinds[type][1]}</span>`, true)}
    ${field('用户名', input('username', current.username, 'required maxlength="256" autocomplete="off"'))}
    ${field('密码', input('password', '', 'type="password" maxlength="1024" autocomplete="new-password"'), source?.hasPassword ? '连接信息不变时，留空可保留现有密码。' : '')}
    ${source?.hasPassword ? '<label class="check-field full"><input type="checkbox" name="clearPassword">清除已保存的密码</label>' : ''}
    <p class="inline-error full" role="alert" hidden></p><p class="dialog-caption full" id="source-result" role="status" hidden></p>
    <div class="dialog-actions full">${action('测试连接', 'test-form', '', 'secondary push')}${cancelButton()}<button class="button" type="submit">保存数据源</button></div>
  </form>`);
}

function sourcePayload(form) {
  const values = new FormData(form);
  const data = Object.fromEntries(values);
  if (data.clearPassword) data.password = '';
  else if (form.dataset.id && !data.password) delete data.password;
  delete data.clearPassword;
  return data;
}

function sqlFields(job) {
  const withSql = Boolean(job.querySql || job.where || job.preSql?.length || job.postSql?.length);
  return `<details class="options full" ${withSql ? 'open' : ''}><summary>SQL 选项</summary><div class="form-grid">
    ${field('源库查询 SQL', textarea('querySql', job.querySql, 'rows="2" maxlength="16000" placeholder="SELECT id, name FROM public.users" spellcheck="false"'), '填写后使用查询结果作为来源，按 SELECT 中的顺序映射至目标字段。', true)}
    ${field('源表过滤条件', input('where', job.where, 'maxlength="4000" placeholder="status = 1" spellcheck="false"'), '只填写 WHERE 后的表达式。', true)}
    ${field('写入前 SQL', textarea('preSql', joinStatements(job.preSql), 'rows="2" maxlength="12000" spellcheck="false"'), '每条语句用空行分隔。')}
    ${field('写入后 SQL', textarea('postSql', joinStatements(job.postSql), 'rows="2" maxlength="12000" spellcheck="false"'), '每条语句用空行分隔。')}
  </div></details>`;
}

function joinStatements(value) { return (value ?? []).join('\n\n'); }

function splitStatements(value) { return value.split(/\r?\n[\t ]*\r?\n/).map((statement) => statement.trim()).filter(Boolean); }

function splitColumns(value) {
  const fields = [];
  let start = 0;
  let quote = '';
  for (let index = 0; index < value.length; index++) {
    const character = value[index];
    if (quote && character === quote) {
      if (value[index + 1] === quote) index++;
      else quote = '';
    } else if (!quote && (character === '"' || character === '`')) {
      quote = character;
    } else if (!quote && (character === ',' || character === '，' || character === '\n')) {
      fields.push(value.slice(start, index).trim());
      start = index + 1;
    }
  }
  fields.push(value.slice(start).trim());
  return fields.filter(Boolean);
}

function endpoint(role, label, job) {
  const datasourceOptions = [['', '请选择数据源'], ...snapshot.sources.map(({ id, name, kind }) => [id, `${name} · ${kinds[kind]?.[0] ?? kind}`])];
  const listId = `${role}-tables`;
  return `<fieldset class="fieldset" data-endpoint="${role}"><legend>${label}</legend><div class="form-grid">
    ${field('数据源', select(`${role}Id`, datasourceOptions, job[`${role}Id`], 'required'), '', true)}
    <div class="full metadata-field">${field('表名', input(`${role}Table`, job[`${role}Table`], `list="${listId}" required maxlength="512" placeholder="例如 public.users" spellcheck="false"`))}${action('加载表', 'load-tables', role, 'secondary small')}<datalist id="${listId}"></datalist></div>
    <div class="full metadata-field align-start">${field('字段', textarea(`${role}Columns`, (job[`${role}Columns`] ?? []).join(', '), 'required maxlength="16000" rows="2" placeholder="id, name, updated_at" spellcheck="false"'), '用逗号或换行分隔，按位置映射字段。')}${action('加载字段', 'load-columns', role, 'secondary small')}</div>
    <div class="full column-picker" hidden></div><p class="full metadata-message" role="status" hidden></p>
    ${role === 'target' ? `<div class="full" id="write-mode">${field('MySQL 写入方式', select('writeMode', [['insert', '插入（INSERT）'], ['update', '重复键时更新'], ['replace', '重复键时替换（REPLACE）']], job.writeMode ?? 'insert'), '替换模式会删除冲突行，再写入新行。')}</div>` : ''}
  </div></fieldset>`;
}

function jobForm(job) {
  if (!job && snapshot.sources.length === 0) {
    const allowed = can('sources.manage');
    dialog('新建同步任务', `<p class="dialog-caption">${allowed ? '至少添加一个数据源后可配置任务。' : '请联系数据源管理员配置连接后再新建任务。'}</p><div class="dialog-actions">${cancelButton()}${allowed ? action('新增数据源', 'add-source', '', '') : ''}</div>`);
    return;
  }
  const current = job ?? {};
  const hasSchedule = Boolean(job?.intervalMinutes);
  dialog(job ? '编辑同步任务' : '新建同步任务', `<form id="job-form" class="form-grid" data-id="${current.id ?? ''}">
    ${field('任务名称', input('name', current.name, 'required maxlength="120" autofocus placeholder="例如 用户表同步"'), '', true)}
    ${endpoint('source', '读取端', current)}${endpoint('target', '写入端', current)}
    <details class="options full" ${current.splitPk || (current.channel ?? 1) > 1 || current.errorLimit ? 'open' : ''}><summary>并发与脏数据</summary><div class="form-grid">
      ${field('切分字段', input('splitPk', current.splitPk, 'maxlength="256" spellcheck="false" placeholder="例如 id"'), '表模式下按该字段拆分读取任务。')}
      ${field('并发通道', input('channel', current.channel ?? 1, 'type="number" min="1" max="32" step="1" required'), '配置切分字段后可启用多通道。')}
      ${field('最大容忍脏数据行数', input('errorLimit', current.errorLimit ?? 0, 'type="number" min="0" step="1" required'))}
    </div></details>
    ${sqlFields(current)}
    <fieldset class="fieldset full"><legend>运行计划</legend><div class="form-grid">
      <label class="check-field full"><input type="checkbox" name="hasSchedule" ${hasSchedule ? 'checked' : ''}>按固定间隔运行</label>
      ${field('间隔（分钟）', input('intervalMinutes', current.intervalMinutes ?? 60, 'type="number" min="1" max="525600" step="1"'))}
      <label class="check-field"><input type="checkbox" name="enabled" ${current.enabled || !hasSchedule ? 'checked' : ''}>启用计划</label>
      <p class="form-note full">每次执行都会向目标表写入数据。启用重复运行前，请核对数据范围和目标表的唯一键。</p>
    </div></fieldset>
    <div class="full" id="job-preview" hidden><p class="dialog-caption">作业 JSON（已隐藏连接密码）</p><pre class="code-block"></pre><div class="dialog-actions">${action('复制 JSON', 'copy', '', 'secondary small')}</div></div>
    <p class="inline-error full" role="alert" hidden></p>
    <div class="dialog-actions full">${action('预览 JSON', 'preview', '', 'secondary push')}${cancelButton()}<button class="button" type="submit">保存任务</button></div>
  </form>`, true);
  syncJobMode(editor.querySelector('form'));
}

function hidePreview(form) {
  form.querySelector('#job-preview').hidden = true;
}

function syncJobMode(form) {
  const controls = form.elements;
  const custom = Boolean(controls.querySql.value.trim());
  controls.sourceTable.disabled = custom;
  controls.sourceColumns.disabled = custom;
  controls.where.disabled = custom;
  controls.splitPk.disabled = custom;
  controls.channel.disabled = custom || !controls.splitPk.value.trim();
  for (const button of form.querySelectorAll('[data-endpoint="source"] [data-action]')) button.disabled = custom || button.hasAttribute('aria-busy');
  controls.intervalMinutes.disabled = !controls.hasSchedule.checked;
  controls.intervalMinutes.required = controls.hasSchedule.checked;
  controls.enabled.disabled = !controls.hasSchedule.checked;
  const mysqlTarget = find('sources', controls.targetId.value)?.kind === 'mysql';
  controls.writeMode.disabled = !mysqlTarget;
  form.querySelector('#write-mode').hidden = !mysqlTarget;
}

function jobPayload(form) {
  const values = new FormData(form);
  return {
    name: values.get('name').trim(), sourceId: Number(values.get('sourceId')), targetId: Number(values.get('targetId')),
    sourceTable: values.get('sourceTable')?.trim() ?? '', targetTable: values.get('targetTable').trim(),
    sourceColumns: splitColumns(values.get('sourceColumns') ?? ''), targetColumns: splitColumns(values.get('targetColumns')),
    where: values.get('where')?.trim() ?? '', querySql: values.get('querySql').trim(), splitPk: values.get('splitPk')?.trim() ?? '',
    channel: Number(values.get('channel') ?? 1), errorLimit: Number(values.get('errorLimit')),
    preSql: splitStatements(values.get('preSql')), postSql: splitStatements(values.get('postSql')),
    intervalMinutes: values.has('hasSchedule') ? Number(values.get('intervalMinutes')) : null, enabled: values.has('enabled'),
    writeMode: values.get('writeMode') ?? 'insert',
  };
}

function metadataMessage(fieldset, text, error = false) {
  const message = fieldset.querySelector('.metadata-message');
  message.textContent = text;
  message.hidden = !text;
  message.classList.toggle('inline-error', error);
}

function resetMetadata(fieldset, tables = false) {
  const picker = fieldset.querySelector('.column-picker');
  picker.hidden = true;
  picker.replaceChildren();
  if (tables) fieldset.querySelector('datalist').replaceChildren();
  metadataMessage(fieldset, '');
}

async function loadMetadata(button, columns) {
  const role = button.dataset.id;
  const form = button.form;
  const fieldset = button.closest('fieldset');
  const source = form.elements[`${role}Id`];
  const table = form.elements[`${role}Table`];
  if (!source.value || columns && !table.value.trim()) {
    metadataMessage(fieldset, columns ? '请先选择数据源和表名。' : '请先选择数据源。', true);
    (source.value ? table : source).focus();
    return;
  }
  const id = source.value;
  const name = table.value.trim();
  button.disabled = true;
  button.setAttribute('aria-busy', 'true');
  metadataMessage(fieldset, columns ? '正在读取字段…' : '正在读取表列表…');
  try {
    const path = columns ? `columns?${new URLSearchParams({ table: name })}` : 'tables';
    const result = await api(`sources/${id}/${path}`, 'GET', undefined, { 'X-DataX-Metadata': '1' });
    if (source.value !== id || !button.isConnected || (columns && table.value.trim() !== name)) return;
    if (columns) {
      const picker = fieldset.querySelector('.column-picker');
      const selected = splitColumns(form.elements[`${role}Columns`].value);
      picker.innerHTML = result.columns.length ? `<div class="column-options">${result.columns.map((name) => `<label><input type="checkbox" name="${role}MetadataColumn" data-column value="${escape(name)}" ${selected.includes(name) ? 'checked' : ''}>${escape(name)}</label>`).join('')}</div>
      <div class="column-actions">${action('全选', 'select-columns', role, 'link')}${action('应用字段', 'apply-columns', role, 'secondary small')}</div>` : '';
      picker.hidden = !result.columns.length;
      metadataMessage(fieldset, result.columns.length ? `找到 ${result.columns.length} 个字段` : '未找到可读取的字段。');
    } else {
      fieldset.querySelector('datalist').replaceChildren(...result.tables.map((name) => new Option(name, name)));
      metadataMessage(fieldset, result.tables.length ? `找到 ${result.tables.length} 张表，可展开列表或输入筛选。` : '未找到可读取的表。');
      if (result.tables.length) table.focus();
    }
  } catch (error) {
    if (button.isConnected && source.value === id && (!columns || table.value.trim() === name)) metadataMessage(fieldset, error.message, true);
  } finally {
    button.disabled = role === 'source' && Boolean(form.elements.querySql.value.trim());
    button.removeAttribute('aria-busy');
  }
}

function applyColumns(button) {
  const role = button.dataset.id;
  const fieldset = button.closest('fieldset');
  const input = button.form.elements[`${role}Columns`];
  const selected = [...fieldset.querySelectorAll('[data-column]:checked')].map((column) => column.value);
  if (!selected.length) {
    metadataMessage(fieldset, '至少选择一个字段。', true);
    return;
  }
  const present = splitColumns(input.value).filter((column) => selected.includes(column));
  input.value = [...present, ...selected.filter((column) => !present.includes(column))].join(', ');
  hidePreview(button.form);
  metadataMessage(fieldset, `已应用 ${selected.length} 个字段，可编辑字段顺序。`);
}

function validateJob(form, data) {
  if (!form.reportValidity()) return false;
  const target = data.targetColumns;
  if (!target.length || target.includes('*')) {
    inlineError(form, '请逐个填写目标表字段。');
    return false;
  }
  if (!data.querySql) {
    const source = data.sourceColumns;
    if (!source.length || source.includes('*') && source.length !== 1) {
      inlineError(form, '请填写源表字段，或单独使用 *。');
      return false;
    }
    if (source[0] !== '*' && source.length !== target.length) {
      inlineError(form, '读取端与写入端的字段数量必须一致。');
      return false;
    }
  }
  return true;
}

function confirmDialog(title, content, label, handler) {
  dialog(title, `<form id="confirm-form"><p class="dialog-caption">${escape(content)}</p><p class="inline-error" role="alert" hidden></p><div class="dialog-actions">${cancelButton()}<button class="button danger" type="submit">${escape(label)}</button></div></form>`);
  editor.querySelector('form').addEventListener('submit', (event) => {
    event.preventDefault();
    const form = event.currentTarget;
    withButton(event.submitter, async () => {
      try { await handler(); }
      catch (error) { inlineError(form, error.message); }
    });
  });
}

async function withButton(button, run) {
  button.disabled = true;
  button.setAttribute('aria-busy', 'true');
  try { await run(); }
  catch (error) { notify(error.message, true); }
  finally {
    button.disabled = false;
    button.removeAttribute('aria-busy');
  }
}

async function afterMutation(message) {
  if (loading) await loading;
  await refresh();
  if (message) notify(message);
}

function prettyConfig(code, data) {
  code.textContent = JSON.stringify(data, null, 2);
}

function savedJson(job, data) {
  dialog(`${job.name} · 作业 JSON`, `<p class="dialog-caption">已隐藏连接密码。</p><pre class="code-block" tabindex="0"></pre><div class="dialog-actions">${action('复制 JSON', 'copy', '', 'secondary')}${action('关闭', 'close', '', '')}</div>`, true);
  prettyConfig(editor.querySelector('.code-block'), data);
}

function openLog(id) {
  const run = find('runs', id);
  dialog(run ? `${run.jobName} · 执行日志` : '执行日志', `<div class="dialog-meta" id="log-meta"></div><pre id="run-log" class="code-block" tabindex="0">正在读取日志…</pre>
    <p class="inline-error" role="alert" hidden></p><div class="dialog-actions">${action('刷新日志', 'reload-log', id, 'secondary push')}${action('停止运行', 'stop-from-log', id, 'danger')}${action('关闭', 'close', '', 'secondary')}</div>`, true);
  const code = editor.querySelector('#run-log');
  code.dataset.id = id;
  editor.querySelector('[data-action="stop-from-log"]').hidden = run?.status !== 'running' || !can('runs.stop');
  refreshLog(code);
}

async function refreshLog(code) {
  clearTimeout(logTimer);
  if (!code.isConnected || !editor.open || code.dataset.loading) return;
  code.dataset.loading = 'true';
  try {
    const run = await api(`runs/${code.dataset.id}`);
    if (!code.isConnected || !editor.open) return;
    const follow = code.scrollHeight - code.scrollTop - code.clientHeight < 20;
    code.textContent = run.log || '暂无日志输出。';
    if (follow) code.scrollTop = code.scrollHeight;
    if (run.jobName) editor.querySelector('#editor-title').textContent = `${run.jobName} · 执行日志`;
    editor.querySelector('#log-meta').innerHTML = `${status(run.status)}<span>开始于 ${date(run.startedAt, true)}</span><span>耗时 ${duration(run.startedAt, run.finishedAt)}</span>`;
    editor.querySelector('[data-action="stop-from-log"]').hidden = run.status !== 'running' || !can('runs.stop');
    inlineError(editor);
    if (run.status === 'running' || run.status === 'stopping') logTimer = setTimeout(() => refreshLog(code), 1500);
    else refresh();
  } catch (error) {
    if (code.isConnected && editor.open) inlineError(editor, error.message);
  } finally {
    delete code.dataset.loading;
  }
}

async function requestStop(id) {
  const run = find('runs', id);
  confirmDialog('停止任务运行', `停止「${run?.jobName ?? '此任务'}」的本次运行？已提交的数据会保留。`, '停止运行', async () => {
    await api(`runs/${id}/stop`, 'POST', {});
    await afterMutation('已请求停止');
    openLog(id);
  });
}

main.addEventListener('input', (event) => { if (event.target.name === 'search') renderRows(event.target); });
main.addEventListener('change', (event) => { if (event.target.name === 'status') renderRows(event.target); });
main.addEventListener('submit', (event) => {
  const form = event.target;
  if (form.id !== 'auth-form') return;
  event.preventDefault();
  const data = Object.fromEntries(new FormData(form));
  const setup = form.dataset.setup === 'true';
  data.username = data.username.trim();
  if ('name' in data) data.name = data.name.trim();
  inlineError(form);
  withButton(event.submitter, async () => {
    try {
      const identity = await api(`auth/${setup ? 'setup' : 'login'}`, 'POST', data);
      authVersion++;
      session = identity;
      workspaceError = '';
      render();
      if (loading) await loading;
      await refresh();
      main.focus();
    } catch (error) {
      if (form.isConnected) inlineError(form, error.message);
    }
  });
});

editor.addEventListener('input', (event) => {
  const field = event.target;
  const form = field.form;
  if (form?.id === 'job-form') {
    syncJobMode(form);
    if (!field.hasAttribute('data-column')) hidePreview(form);
    if (field.name === 'querySql' && field.value.trim()) resetMetadata(form.querySelector('[data-endpoint="source"]'));
    if (field.name === 'sourceTable' || field.name === 'targetTable') resetMetadata(field.closest('fieldset'));
  }
  if (form?.id === 'source-form') {
    form.querySelector('#source-result').hidden = true;
    if (field.name === 'password' && field.value && form.elements.clearPassword) form.elements.clearPassword.checked = false;
  }
});

editor.addEventListener('change', (event) => {
  const field = event.target;
  const form = field.form;
  if (form?.id === 'source-form' && field.name === 'kind') {
    const [, hint] = kinds[field.value];
    form.elements.jdbcUrl.placeholder = hint;
    editor.querySelector('#jdbc-example').textContent = hint;
  }
  if (form?.id === 'source-form' && field.name === 'clearPassword' && field.checked) form.elements.password.value = '';
  if (form?.id === 'job-form') {
    syncJobMode(form);
    if (field.name === 'sourceId' || field.name === 'targetId') resetMetadata(field.closest('fieldset'), true);
  }
});

editor.addEventListener('invalid', (event) => {
  const group = event.target.closest('details');
  if (group) group.open = true;
}, true);

editor.addEventListener('submit', (event) => {
  const form = event.target;
  if (!['source-form', 'job-form', 'access-form', 'grant-form'].includes(form.id)) return;
  event.preventDefault();
  inlineError(form);
  if (form.id === 'access-form' || form.id === 'grant-form') {
    const id = form.dataset.id;
    const page = form.dataset.list;
    const grant = form.id === 'grant-form';
    const path = grant ? `access/roles/${id}/permissions` : `access/${page}${id ? `/${id}` : ''}`;
    const data = grant ? { permissions: new FormData(form).getAll('permission') } : accessPayload(form);
    withButton(event.submitter, async () => {
      try {
        await api(path, id ? 'PUT' : 'POST', data);
        if (form.isConnected) editor.close();
        await afterMutation(grant ? '权限已保存' : '已保存');
      } catch (error) { if (form.isConnected) inlineError(form, error.message); }
    });
    return;
  }
  const list = form.id === 'source-form' ? 'sources' : 'jobs';
  const data = list === 'sources' ? sourcePayload(form) : jobPayload(form);
  const id = form.dataset.id;
  if (list === 'jobs' && !validateJob(form, data)) return;
  withButton(event.submitter, async () => {
    try {
      await api(id ? `${list}/${id}` : list, id ? 'PUT' : 'POST', data);
      if (form.isConnected) editor.close();
      await afterMutation(list === 'sources' ? '数据源已保存' : '同步任务已保存');
    } catch (error) { if (form.isConnected) inlineError(form, error.message); }
  });
});

const actions = {
  'retry-auth': () => refresh(),
  'add-access': (_, page) => accessForm(page),
  'edit-access': (_, path) => {
    const [page, id] = path.split('/');
    const item = accessItem(page, id);
    if (item) accessForm(page, item);
  },
  'delete-access': (_, path) => {
    const [page, id] = path.split('/');
    const item = accessItem(page, id);
    if (!item) return;
    confirmDialog('确认删除', `删除「${item.name}」？`, '删除', async () => {
      await api(`access/${page}/${id}`, 'DELETE');
      editor.close();
      await afterMutation('已删除');
    });
  },
  'edit-permissions': (_, id) => {
    const role = accessItem('roles', id);
    if (role) permissionForm(role);
  },
  'add-source': () => sourceForm(),
  'edit-source': (_, id) => { const source = find('sources', id); if (source) sourceForm(source); },
  'test-source': (button, id) => withButton(button, async () => {
    await api(`sources/${id}/test`, 'POST', {});
    notify('数据库连接成功');
  }),
  'test-form': (button) => {
    const form = button.form;
    if (!form.reportValidity()) return;
    inlineError(form);
    form.querySelector('#source-result').hidden = true;
    const data = sourcePayload(form);
    if (form.dataset.id) data.id = Number(form.dataset.id);
    withButton(button, async () => {
      try {
        await api('sources/test', 'POST', data);
        const message = form.querySelector('#source-result');
        message.textContent = '数据库连接成功。';
        message.hidden = false;
      } catch (error) { inlineError(form, error.message); }
    });
  },
  'delete-source': (_, id) => {
    const source = find('sources', id);
    if (!source) return;
    confirmDialog('删除数据源', `删除「${source.name}」的连接配置？`, '删除数据源', async () => {
      await api(`sources/${id}`, 'DELETE');
      editor.close();
      await afterMutation('数据源已删除');
    });
  },
  'add-job': () => jobForm(),
  'edit-job': (_, id) => { const job = find('jobs', id); if (job) jobForm(job); },
  'delete-job': (_, id) => {
    const job = find('jobs', id);
    if (!job) return;
    confirmDialog('删除同步任务', `删除「${job.name}」并取消运行计划？`, '删除任务', async () => {
      await api(`jobs/${id}`, 'DELETE');
      editor.close();
      await afterMutation('同步任务已删除');
    });
  },
  'toggle-schedule': (button, id) => withButton(button, async () => {
    const job = find('jobs', id);
    if (!job) return;
    const { nextRunAt, updatedAt, id: jobId, ...data } = job;
    await api(`jobs/${jobId}`, 'PUT', { ...data, enabled: !job.enabled });
    await afterMutation(job.enabled ? '已暂停运行计划' : '已启用运行计划');
  }),
  'job-json': (button, id) => withButton(button, async () => {
    const job = find('jobs', id);
    if (job) savedJson(job, await api(`jobs/${id}/json`));
  }),
  preview: (button) => {
    const form = button.form;
    const data = jobPayload(form);
    inlineError(form);
    if (!validateJob(form, data)) return;
    withButton(button, async () => {
      try {
        const dataxJob = await api('jobs/preview', 'POST', data);
        const preview = form.querySelector('#job-preview');
        prettyConfig(preview.querySelector('.code-block'), dataxJob);
        preview.hidden = false;
        preview.scrollIntoView({ block: 'nearest' });
      } catch (error) { inlineError(form, error.message); }
    });
  },
  'load-tables': (button) => loadMetadata(button, false),
  'load-columns': (button) => loadMetadata(button, true),
  'select-columns': (button) => {
    for (const checkbox of button.closest('fieldset').querySelectorAll('[data-column]')) checkbox.checked = true;
  },
  'apply-columns': (button) => applyColumns(button),
  copy: (button) => withButton(button, async () => {
    const code = button.closest('#job-preview, .dialog-inner').querySelector('.code-block');
    try {
      await navigator.clipboard.writeText(code.textContent);
      const label = button.textContent;
      button.textContent = '已复制';
      setTimeout(() => { button.textContent = label; }, 1600);
    } catch {
      const selection = getSelection();
      const range = document.createRange();
      range.selectNodeContents(code);
      selection.removeAllRanges();
      selection.addRange(range);
      button.textContent = '已选中，按快捷键复制';
    }
  }),
  run: (button, id) => withButton(button, async () => {
    const result = await api(`jobs/${id}/run`, 'POST', {});
    await afterMutation('任务已提交');
    if (can('runs.view')) openLog(result.id);
  }),
  log: (_, id) => openLog(id),
  'reload-log': () => refreshLog(editor.querySelector('#run-log')),
  stop: (_, id) => requestStop(id),
  'stop-from-log': (_, id) => requestStop(id),
  close: () => editor.close(),
};

document.addEventListener('click', (event) => {
  const button = event.target.closest('button[data-action]');
  if (button && !button.disabled) actions[button.dataset.action]?.(button, button.dataset.id);
});
editor.addEventListener('close', () => {
  clearTimeout(logTimer);
  if (!editor.open) editor.replaceChildren();
});
refreshButton.addEventListener('click', () => refresh(true));
document.querySelector('#logout').addEventListener('click', (event) => {
  withButton(event.currentTarget, async () => {
    await api('auth/logout', 'POST', {});
    invalidateSession();
    main.querySelector('input')?.focus();
  });
});
document.querySelector('.skip-link').addEventListener('click', (event) => {
  event.preventDefault();
  main.focus();
});
window.addEventListener('hashchange', () => {
  if (!session?.user) return;
  render();
  main.focus();
  if (loading) loading.then(() => refresh());
  else refresh();
});
document.addEventListener('visibilitychange', () => { if (!document.hidden) refresh(); });
render();
refresh();
setInterval(() => { if (!document.hidden) refresh(); }, 4000);
