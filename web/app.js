const main = document.querySelector('#main');
const editor = document.querySelector('#editor');
const notice = document.querySelector('#notification');
const refreshButton = document.querySelector('#refresh');
const shell = document.querySelector('#shell');
const sidebar = document.querySelector('.sidebar');
const topbar = document.querySelector('.topbar');
const pages = {
  overview: ['运行概览', '查看数据库同步任务与执行情况。'],
  sources: ['数据源', '管理源库和目标库的连接信息。'],
  jobs: ['同步任务', '配置源表到目标表的同步规则和运行计划。'],
  runs: ['执行记录', '查看运行状态、耗时和执行日志。'],
  data: ['数据浏览', '查看已连接数据源的表、视图、字段和数据。'],
  metadata: ['标准数据集', '从数据源提取字段，或手动维护可复用的数据集标准。'],
  apis: ['接口管理', '将数据源中的表或视图发布为只读 JSON 接口。'],
  users: ['用户管理', '管理登录账号、所属机构和角色。'],
  roles: ['角色管理', '维护可分配给用户的角色。'],
  organizations: ['机构管理', '设置机构及其上下级关系。'],
  apps: ['应用管理', '管理机构的应用凭据，并分配可调用的数据接口。'],
  permissions: ['权限管理', '管理自定义权限，并为角色配置访问权。'],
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
let sourceDirectory;
let endpointState;
let applicationState;
let metadataState;
let mappingState;
let browsing = {};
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
  clearDataWorkspace();
  workspaceError = '';
  if (editor.open) editor.close();
  render();
}

function clearDataWorkspace() {
  sourceDirectory = undefined;
  endpointState = undefined;
  applicationState = undefined;
  metadataState = undefined;
  mappingState = undefined;
  filters.apps = { search: '' };
  browsing = {};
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
        clearDataWorkspace();
        render();
      }
      const page = currentPage();
      const [state, access, directory, endpoints, applications, metadata, mappings] = await Promise.all([
        syncPages.some((page) => can(`${page}.view`)) ? api('state') : Promise.resolve(undefined),
        accessPages.includes(page) ? api('access/state') : Promise.resolve(accessState),
        can('data.view') && (page === 'data' || page === 'apis')
          ? api('data/sources').then((result) => result.sources) : Promise.resolve(sourceDirectory),
        page === 'apis' ? api('data/endpoints') : Promise.resolve(endpointState),
        page === 'apps' ? api('apps') : Promise.resolve(applicationState),
        page === 'metadata' ? api('metadata') : Promise.resolve(metadataState),
        page === 'metadata' || page === 'data' ? api('metadata/mappings') : Promise.resolve(mappingState),
      ]);
      if (version !== authVersion) return;
      const day = dateKey(new Date());
      const directoryChanged = JSON.stringify(directory) !== JSON.stringify(sourceDirectory);
      const endpointsChanged = JSON.stringify(endpoints) !== JSON.stringify(endpointState);
      const applicationsChanged = JSON.stringify(applications) !== JSON.stringify(applicationState);
      const mappingsChanged = JSON.stringify(mappings) !== JSON.stringify(mappingState);
      const changed = identityChanged || day !== overviewDay || JSON.stringify(state) !== JSON.stringify(snapshot)
        || JSON.stringify(access) !== JSON.stringify(accessState) || directoryChanged || endpointsChanged || applicationsChanged
        || JSON.stringify(metadata) !== JSON.stringify(metadataState) || mappingsChanged || workspaceError;
      overviewDay = day;
      snapshot = state;
      accessState = access;
      sourceDirectory = directory;
      endpointState = endpoints;
      applicationState = applications;
      metadataState = metadata;
      mappingState = mappings;
      if (browsing.sourceId && !directory?.some(({ id }) => id === browsing.sourceId)) browsing = {};
      workspaceError = '';
      if (changed && (page !== 'data' || identityChanged || directoryChanged || document.querySelector('.workspace-error'))) render();
      else if (page === 'data' && mappingsChanged) updateBrowseMappings();
      if (showNotice && page === 'data' && browsing.sourceId) selectBrowseSource(browsing.sourceId);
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

function metric(label, value, unit) {
  return `<article class="metric"><p class="metric-label">${label}</p><strong>${value}</strong>${unit ? `<span class="metric-unit">${unit}</span>` : ''}</article>`;
}

function overview() {
  const { sourceCount, jobCount, activity } = snapshot.overview ?? {
    sourceCount: snapshot.sources.length, jobCount: snapshot.jobs.length, activity: snapshot.runs,
  };
  const today = activity.filter(({ startedAt }) => dateKey(startedAt) === dateKey(new Date()));
  const completed = today.filter(({ status }) => status === 'success' || status === 'failed');
  const rate = completed.length ? Math.round(completed.filter(({ status }) => status === 'success').length / completed.length * 100) : '—';
  const shortcuts = [
    ['sources', 'database', '连接数据源', '配置源库和目标库', '查看数据源 →'],
    ['metadata', 'metadata', '维护数据集标准', '从数据源提取字段或手动定义', '标准数据集 →'],
    ['jobs', 'jobs', '构建同步任务', '选择表、字段和运行频率', '查看任务 →'],
    ['runs', 'runs', '检查执行结果', '查看进度与日志', '查看记录 →'],
  ].filter(([page]) => can(`${page}.view`));
  return `<section class="metrics" aria-label="工作区指标">
      ${metric('已配置数据源', formatNumber.format(sourceCount), '个')}
      ${metric('同步任务', formatNumber.format(jobCount), '个')}
      ${metric('今日执行', formatNumber.format(today.length), '次')}
      ${metric('今日成功率', rate, completed.length ? '%' : '')}
    </section>
    <div class="overview-grid${shortcuts.length ? '' : ' full-width'}">
      <section class="panel" aria-labelledby="activity-title"><header class="panel-head"><h2 id="activity-title">执行趋势</h2><span class="panel-subtitle">近 7 天 · 次 / 日</span></header>${chart(activity)}</section>
      ${shortcuts.length ? `<section class="panel" aria-labelledby="setup-title"><header class="panel-head"><h2 id="setup-title">工作入口</h2></header>
        <ul class="setup">${shortcuts.map(([page, symbol, title, hint, link]) => `<li><span class="setup-icon">${icon(symbol)}</span><span><strong>${title}</strong><small>${hint}</small></span>${pageLink(link, page)}</li>`).join('')}</ul>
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
  if (page === 'permissions') return permissionCatalog();
  if (accessPages.includes(page)) return accessRows(page);
  if (page === 'apis') return endpointRows();
  if (page === 'apps') return applicationRows();
  if (page === 'metadata') return metadataRows();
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
  const placeholder = { sources: '搜索数据源…', apis: '搜索接口…', apps: '搜索应用…', jobs: '搜索任务…', runs: '搜索任务…', metadata: '搜索名称、编码或来源…' }[page] ?? '按名称搜索…';
  return `<section class="panel" aria-label="${pages[page][0]}">
    <div class="toolbar"><div class="filters">
      <input type="search" name="search" aria-label="搜索${pages[page][0]}" value="${escape(filter.search)}" placeholder="${placeholder}">
      ${page === 'runs' ? `<select name="status" aria-label="执行状态"><option value="">全部状态</option>${Object.entries(statuses).map(([key, label]) => `<option value="${key}" ${key === filter.status ? 'selected' : ''}>${label}</option>`).join('')}</select>` : ''}
      ${page === 'apps' ? applicationFilters(filter) : ''}
    </div><p class="count">共 ${formatNumber.format(items.length)} 条</p></div>
    ${page === 'apps' ? applicationAssignment() : ''}
    <div id="rows">${rows}</div></section>`;
}

function accessItem(list, id) {
  return accessState?.[list]?.find((item) => String(item.id) === String(id));
}

function accessRowActions(page, item) {
  const editable = can(`${page}.manage`) && !item.builtin;
  let buttons = editable ? action('编辑', 'edit-access', `${page}/${item.id}`) : '';
  if (page === 'roles' && !item.builtin && can('permissions.manage')) buttons += action('配置权限', 'edit-permissions', item.id);
  if (page === 'organizations' && can('apps.view')) buttons += action('管理应用', 'apps-by-org', item.id);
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
    ${options.map((item) => {
      const { id, name, description } = item;
      const hint = [description, permissionCoverage(item)].filter(Boolean).join('。');
      return `<label class="permission-option"><input type="checkbox" name="permission" value="${escape(id)}" aria-label="${escape(name)}" ${hint ? `aria-describedby="permission-hint-${escape(id)}"` : ''} ${selected.includes(id) ? 'checked' : ''}><span><strong>${escape(name)}</strong>${hint ? `<small id="permission-hint-${escape(id)}">${escape(hint)}</small>` : ''}</span></label>`;
    }).join('')}
  </fieldset>`).join('');
}

function permissionCoverage({ grants = [] }) {
  if (!grants.length) return '';
  return `包含 ${grants.map((id) => accessItem('permissions', id)?.name ?? id).join('、')}`;
}

function permissionCatalog() {
  const filter = filters.permissions;
  const items = (accessState.permissions ?? []).filter(({ id, name, group, description, builtin }) =>
    (!filter.status || filter.status === (builtin === false ? 'custom' : 'builtin'))
    && matches(filter.search, id, name, group, description));
  if (!items.length) return { items, rows: empty('没有匹配的权限', '试试其他搜索词或权限类型。', 'permissions') };
  const groups = permissionGroups(items);
  const rows = `<div class="permission-catalog">${[...groups].map(([group, options]) => `<section class="permission-catalog-group"><h3>${escape(group)}</h3><ul>
    ${options.map((item) => {
      const { id, name, description, builtin, grants = [] } = item;
      const custom = builtin === false;
      const editable = custom && can('permissions.manage') && grants.every(can);
      const buttons = editable ? `<div class="cell-actions">${action('编辑', 'edit-permission-item', id)}${action('删除', 'delete-permission-item', id, 'link danger')}</div>` : '';
      const coverage = permissionCoverage(item);
      return `<li><div class="permission-entry"><div class="permission-name"><strong>${escape(name)}</strong>${custom ? '<span class="tag">自定义</span>' : ''}<code>${escape(id)}</code></div>
        ${description ? `<p>${escape(description)}</p>` : ''}${coverage ? `<p>${escape(coverage)}</p>` : ''}</div>${buttons}</li>`;
    }).join('')}
  </ul></section>`).join('')}</div>`;
  return { items, rows };
}

function permissionsPage() {
  const roles = accessState.roles ?? [];
  const canAssign = can('permissions.manage');
  const roleRows = roles.map(({ id, name, description, permissions, builtin }) => `<tr>
    <td><strong>${escape(name)}</strong>${description ? `<span class="subline">${escape(description)}</span>` : ''}</td>
    <td class="grant-count">${formatNumber.format(permissions.length)} 项</td>
    <td><div class="cell-actions">${action(canAssign && !builtin ? '配置权限' : '查看权限', 'edit-permissions', id)}</div></td></tr>`);
  const { items, rows } = permissionCatalog();
  return `<div class="access-grid">
    <section class="panel permission-directory" aria-labelledby="permission-catalog-title"><header class="panel-head"><h2 id="permission-catalog-title">权限目录</h2>
      ${action('转到角色授权', 'jump-role-grants', '', 'link role-grants-jump')}</header>
      <div class="toolbar"><div class="filters"><input type="search" name="search" aria-label="搜索权限" value="${escape(filters.permissions.search)}" placeholder="搜索权限…">
        ${select('status', [['', '全部权限'], ['builtin', '内置权限'], ['custom', '自定义权限']], filters.permissions.status, 'aria-label="权限类型"')}</div>
        <p class="count" aria-live="polite">共 ${formatNumber.format(items.length)} 条</p></div>
      <div id="rows">${rows}</div></section>
    <section class="panel role-grants" tabindex="-1" aria-labelledby="role-grants-title"><header class="panel-head"><h2 id="role-grants-title">角色授权</h2></header>
      ${roleRows.length ? table(['角色', '已分配', '操作'], roleRows) : empty('暂无角色', can('roles.manage') ? '新建角色后即可分配权限。' : '已有角色会显示在这里。', 'roles')}
    </section>
  </div>`;
}

const objectKinds = { table: '表', view: '视图' };
const maxQueryOffset = 100000;
const maxQueryColumns = 128;
const maxQueryFilters = 32;

function sourceOptions() {
  return [['', '选择数据源'], ...(sourceDirectory ?? []).map(({ id, name, kind }) => [id, `${name} · ${kinds[kind]?.[0] ?? kind}`])];
}

function objectLabel(object) {
  return `${object.schema}.${object.name}`;
}

function dataPath(sourceId) {
  return `data/sources/${sourceId}`;
}

function loadColumns(sourceId, { schema, name }) {
  return api(`${dataPath(sourceId)}/columns?${new URLSearchParams({ schema, name })}`);
}

function browsingPage() {
  if (!sourceDirectory.length) return `<section class="panel">${empty('暂无数据源', '添加并保存数据库连接后，即可浏览表和视图。', 'database')}</section>`;
  return `<div class="data-grid">
    <section class="panel data-directory" aria-labelledby="data-directory-title">
      <header class="panel-head"><h2 id="data-directory-title">对象目录</h2></header>
      <div class="data-controls">
        ${field('数据源', select('browseSource', sourceOptions(), browsing.sourceId))}
        ${browsing.objects?.length ? `<div class="data-object-filters">
          ${input('objectSearch', browsing.search, 'type="search" aria-label="搜索表或视图" placeholder="搜索表或视图…"')}
          ${select('objectKind', [['', '全部类型'], ['table', '表'], ['view', '视图']], browsing.kind ?? '', 'aria-label="对象类型"')}
        </div>` : ''}
      </div>
      <div id="data-objects">${browseObjects()}</div>
    </section>
    <div class="data-detail" id="data-detail">${browseDetail()}</div>
  </div>`;
}

function browseObjects() {
  if (browsing.catalogError) return `<p class="inline-error data-message" role="alert">${escape(browsing.catalogError)} ${action('重试', 'reload-catalog')}</p>`;
  if (!browsing.sourceId) return '';
  if (!browsing.objects) return '<p class="data-message" role="status">正在读取对象目录…</p>';
  const items = browsing.objects.map((object, index) => ({ object, index })).filter(({ object }) =>
    (!browsing.kind || object.kind === browsing.kind) && matches(browsing.search ?? '', objectLabel(object))
  );
  if (!items.length) return `<p class="data-message muted">${browsing.objects.length ? '没有匹配的表或视图。' : '此数据源中没有可查看的表或视图。'}</p>`;
  return `<ul class="data-object-list" aria-label="表和视图">${items.map(({ object, index }) => `<li>
    <button type="button" data-action="browse-object" data-id="${index}" aria-pressed="${object === browsing.object}" class="data-object">
      <span class="data-object-name"><strong>${escape(object.name)}</strong><small>${escape(object.schema)}</small></span>
      <span class="tag">${escape(objectKinds[object.kind] ?? object.kind)}</span>
    </button></li>`).join('')}</ul>`;
}

function browseDetail() {
  const { object, columns, columnsError, query, result } = browsing;
  if (!object) return `<section class="panel">${empty('选择表或视图', '从对象目录选择要浏览的数据。', 'data')}</section>`;
  const header = `<header class="panel-head data-object-header"><div><h2>${escape(object.name)}</h2><span class="panel-subtitle mono">${escape(object.schema)}</span></div>
    <div class="metadata-object-actions"><span class="tag">${escape(objectKinds[object.kind] ?? object.kind)}</span>
      ${columns?.length && can('metadata.manage') ? action('设为标准数据集', 'standardize-object', '', 'secondary small') + action('配置字段映射', 'map-browse-object', '', 'secondary small') : ''}</div></header>`;
  if (columnsError || !columns) {
    const feedback = columnsError ? `<p role="alert" class="inline-error data-message">${escape(columnsError)} ${action('重试', 'browse-object', browsing.objects.indexOf(object))}</p>` : '<p role="status" class="data-message">正在读取字段…</p>';
    return `<section class="panel">${header}${feedback}</section>`;
  }
  if (!columns.length) return `<section class="panel">${header}<p class="data-message">此对象没有可查询的字段。</p></section>`;
  const choices = [['', '默认顺序'], ...columns.map(({ name }) => [name, name])];
  const hasDescriptions = columns.some(({ description }) => description);
  const rows = columns.map(({ name, dataType, nullable, description }, index) => `<tr><td><label class="check-field data-field-choice">
    <input type="checkbox" name="queryColumn" value="${escape(name)}" ${(query?.columns.length ? query.columns.includes(name) : index < maxQueryColumns) ? 'checked' : ''}><code>${escape(name)}</code>
    </label></td><td><code>${escape(dataType)}</code></td><td>${nullable ? '是' : '否'}</td>${hasDescriptions ? `<td>${escape(description || '—')}</td>` : ''}</tr>`);
  return `<section class="panel">${header}
    <form id="browse-query">
      <details class="data-fields" open><summary>查询字段 <span class="muted">共 ${columns.length} 列</span></summary>
        ${table(['字段', '数据类型', '可为空', ...(hasDescriptions ? ['说明'] : [])], rows)}
      </details>
      <div class="data-controls query-controls">
        <div id="browse-mapping">${browseMappingControl(query?.mappingId)}</div>
        <fieldset class="fieldset"><legend>等值筛选</legend>
          <div id="browse-filters">${Object.entries(query?.filters ?? {}).map(([name, value]) => browseFilterRow(name, value)).join('')}</div>
          ${action('+ 添加条件', 'add-browse-filter', '', 'link')}
        </fieldset>
        <div class="form-grid query-order">
          ${field('排序字段', select('querySort', choices, query?.orderBy ?? ''))}
          ${field('排序方向', select('queryDirection', [['asc', '升序'], ['desc', '降序']], query?.descending ? 'desc' : 'asc', query?.orderBy ? '' : 'disabled'))}
        </div>
        <div class="data-query-actions">
          ${field('每页行数', select('queryLimit', [[25, '25'], [50, '50'], [100, '100'], [200, '200']], query?.limit ?? 50))}
          <button type="submit" class="button">查询数据</button>
          ${can('apis.manage') ? action('发布为接口', 'publish-object', '', 'secondary') : ''}
        </div>
        <p class="inline-error" role="alert" hidden></p>
      </div>
    </form>
  </section><section class="panel" id="browse-results" aria-label="查询结果" ${result ? '' : 'hidden'}>${result ? browseResults(result, query) : ''}</section>`;
}

async function selectBrowseSource(sourceId) {
  const selection = { sourceId };
  browsing = selection;
  updateBrowseWorkspace();
  if (!sourceId) return;
  try {
    selection.objects = (await api(`${dataPath(sourceId)}/objects`)).objects;
  } catch (error) { selection.catalogError = error.message; }
  if (browsing === selection) updateBrowseWorkspace();
}

function updateBrowseWorkspace() {
  if (currentPage() !== 'data' || !sourceDirectory) return;
  const directory = main.querySelector('.data-grid');
  if (directory) {
    const focused = document.activeElement?.name;
    directory.outerHTML = browsingPage();
    if (focused === 'browseSource') main.querySelector('[name="browseSource"]')?.focus();
  } else render();
}

async function selectBrowseObject(index) {
  const object = browsing.objects?.[index];
  if (!object) return;
  const selection = { ...browsing, object, columns: undefined, columnsError: undefined, query: undefined, result: undefined };
  browsing = selection;
  updateBrowseObjects(index);
  updateBrowseDetail();
  try {
    selection.columns = (await loadColumns(selection.sourceId, object)).columns;
  } catch (error) { selection.columnsError = error.message; }
  if (browsing === selection) updateBrowseDetail();
}

function updateBrowseObjects(focus) {
  const objects = main.querySelector('#data-objects');
  if (!objects) return;
  objects.innerHTML = browseObjects();
  if (focus !== undefined) objects.querySelector(`[data-id="${focus}"]`)?.focus();
}

function updateBrowseDetail() {
  const detail = main.querySelector('#data-detail');
  if (!detail) return;
  detail.innerHTML = browseDetail();
  const form = detail.querySelector('#browse-query');
  if (form) applyBrowseMapping(form);
}

function browseFilterRow(name = '', value = '') {
  const choices = [['', '选择字段'], ...browsing.columns.map(({ name }) => [name, name])];
  return `<div class="query-filter-row">
    ${select('filterField', choices, name, 'required aria-label="筛选字段"')}
    ${input('filterValue', value, 'aria-label="等于" placeholder="等于…" maxlength="4096"')}
    ${action('移除', 'remove-browse-filter', '', 'link')}
  </div>`;
}

function addBrowseFilter(button) {
  const conditions = button.form.querySelector('#browse-filters');
  if (conditions.childElementCount >= maxQueryFilters) {
    inlineError(button.form, `最多添加 ${maxQueryFilters} 个筛选条件。`);
    return;
  }
  conditions.insertAdjacentHTML('beforeend', browseFilterRow());
  conditions.lastElementChild.querySelector('select').focus();
}

function browseQuery(form) {
  const data = new FormData(form);
  const mappingId = Number(data.get('browseMapping')) || undefined;
  const columns = data.getAll('queryColumn');
  if (!mappingId && !columns.length) throw new Error('至少选择一个查询字段。');
  if (!mappingId && columns.length > maxQueryColumns) throw new Error(`最多选择 ${maxQueryColumns} 个查询字段。`);
  const fieldNames = data.getAll('filterField');
  if (new Set(fieldNames).size !== fieldNames.length) throw new Error('每个字段只能设置一个等值条件。');
  const values = data.getAll('filterValue');
  return {
    schema: browsing.object.schema,
    name: browsing.object.name,
    columns: mappingId || columns.length === browsing.columns.length ? [] : columns,
    ...(mappingId ? { mappingId } : {}),
    filters: Object.fromEntries(fieldNames.map((name, index) => [name, values[index]])),
    orderBy: data.get('querySort') || null,
    descending: data.get('queryDirection') === 'desc',
    limit: Number(data.get('queryLimit')),
    offset: 0,
  };
}

function resultCell(value) {
  if (value === null) return '<span class="muted">NULL</span>';
  if (value === '') return '<span class="muted">空字符串</span>';
  return escape(typeof value === 'object' ? JSON.stringify(value) : value);
}

function browseResults(result, query) {
  const { columns, rows, hasMore } = result;
  const first = rows.length ? query.offset + 1 : 0;
  const last = rows.length ? query.offset + rows.length : 0;
  const rowMarkup = rows.map((row) => `<tr>${row.map((value) => `<td>${resultCell(value)}</td>`).join('')}</tr>`);
  return `<header class="panel-head"><h2>查询结果</h2><span class="panel-subtitle" role="status">${rows.length ? `显示第 ${first}–${last} 行` : '0 行'}</span></header>
    ${rowMarkup.length ? `<div class="data-result-table">${table(columns.map(escape), rowMarkup)}</div>` : '<p class="data-message">未查询到符合条件的数据。</p>'}
    <div class="data-controls data-pagination">
      ${query.offset ? action('上一页', 'data-page', '-1', 'secondary small') : ''}
      ${hasMore && query.offset + query.limit <= maxQueryOffset ? action('下一页', 'data-page', '1', 'secondary small') : ''}
    </div>`;
}

function mappingsForBrowse() {
  if (!browsing.object) return [];
  return (mappingState?.mappings ?? []).filter(({ origin }) => origin.sourceId === browsing.sourceId
    && origin.schema === browsing.object.schema && origin.object === browsing.object.name);
}

function browseMappingControl(id) {
  const choices = mappingsForBrowse();
  if (!choices.length) return '';
  return field('结果字段', select('browseMapping', [['', '原始字段'], ...choices.map((mapping) => [mapping.id, mappingLabel(mapping)])], id),
    '选择标准数据集后，结果按字段映射输出。筛选和排序仍使用源字段。');
}

function updateBrowseMappings() {
  const form = main.querySelector('#browse-query');
  const container = form?.querySelector('#browse-mapping');
  if (!container) return;
  const id = form.elements.browseMapping?.value ?? browsing.query?.mappingId;
  container.innerHTML = browseMappingControl(id);
  applyBrowseMapping(form);
}

function applyBrowseMapping(form) {
  const mapped = Boolean(form.elements.browseMapping?.value);
  for (const column of form.querySelectorAll('[name="queryColumn"]')) column.disabled = mapped;
}

async function runBrowseQuery(button, query) {
  const selection = browsing;
  const form = main.querySelector('#browse-query');
  const results = main.querySelector('#browse-results');
  if (!form || !results || selection.queryBusy) return;
  inlineError(form);
  selection.queryBusy = true;
  results.setAttribute('aria-busy', 'true');
  await withButton(button, async () => {
    try {
      const result = await api(`${dataPath(selection.sourceId)}/query`, 'POST', query);
      if (browsing !== selection) return;
      selection.query = query;
      selection.result = result;
      const currentResults = main.querySelector('#browse-results');
      if (currentResults) {
        currentResults.hidden = false;
        currentResults.innerHTML = browseResults(result, query);
        if (button.dataset.action === 'data-page') (currentResults.querySelector(`[data-id="${button.dataset.id}"]`) ?? currentResults.querySelector('button'))?.focus();
      }
    } catch (error) {
      if (browsing === selection && form.isConnected) inlineError(form, error.message);
    } finally {
      selection.queryBusy = false;
      results.removeAttribute('aria-busy');
    }
  });
}

function endpointRows() {
  const all = endpointState.endpoints;
  const items = all.filter(({ name, slug, schema, object }) => matches(filters.apis.search, name, slug, `${schema}.${object}`));
  const rows = items.map((endpoint) => {
    const { id, name, slug, sourceId, schema, object, enabled, legacyTokenEnabled, applications } = endpoint;
    const source = sourceDirectory?.find((source) => source.id === sourceId);
    const change = can('apis.manage') && can('data.view') ? `${action('编辑', 'edit-endpoint', id)}${action(enabled ? '停用' : '启用', 'toggle-endpoint', id)}` : '';
    const rotate = legacyTokenEnabled && can('apis.manage') && can('data.view') ? action('轮换旧密钥', 'rotate-endpoint', id) : '';
    const revoke = legacyTokenEnabled && can('apis.manage') ? action('停用旧密钥', 'revoke-endpoint-token', id, 'link danger') : '';
    const remove = can('apis.manage') ? action('删除', 'delete-endpoint', id, 'link danger') : '';
    return `<tr><td><strong>${escape(name)}</strong><span class="subline mono">/open/v1/${escape(slug)}</span></td>
      <td>${escape(source?.name ?? `数据源 #${sourceId}`)}<span class="subline mono">${escape(`${schema}.${object}`)}</span></td>
      <td><span class="tag${enabled ? ' success' : ''}">${enabled ? '已启用' : '已停用'}</span>${legacyTokenEnabled ? '<span class="subline">兼容旧密钥</span>' : ''}</td>
      ${can('apps.view') ? `<td><div class="app-tags">${(applications ?? []).map((app) => `<span class="tag${app.enabled ? ' success' : ''}">${escape(app.name)} · ${app.enabled ? '启用' : '停用'}</span>`).join('') || '未授权'}</div>
        ${action('查看应用', 'apps-by-endpoint', id)}${can('apps.manage') && can('apps.grant') ? action('分配应用', 'apps-assign-endpoint', id) : ''}</td>` : ''}
      <td><div class="cell-actions">${action('调用说明', 'endpoint-usage', id)}${change}${rotate}${revoke}${remove}</div></td></tr>`;
  });
  return { items, rows: rows.length ? table(['接口', '数据对象', '状态', ...(can('apps.view') ? ['已授权应用'] : []), '操作'], rows)
    : items.length !== all.length ? empty('没有匹配的接口', '试试其他搜索词。', 'apis')
    : empty('暂无已配置接口', '已保存的表和视图接口会显示在这里。', 'apis') };
}

function endpointForm(endpoint) {
  const current = endpoint ?? {};
  const selected = current.object ? { schema: current.schema, name: current.object } : undefined;
  dialog(endpoint?.id ? '编辑接口' : '新建接口', `<form id="endpoint-form" class="form-grid" data-id="${endpoint?.id ?? ''}">
    ${field('接口名称', input('endpointName', current.name, 'required maxlength="120" autofocus'))}
    ${field('接口路径', input('endpointSlug', current.slug, 'required maxlength="80" pattern="[a-z0-9]+(?:-[a-z0-9]+)*" spellcheck="false" autocapitalize="none" placeholder="customer-orders"'), '使用小写字母、数字和连字符。')}
    ${field('数据源', select('publishSource', sourceOptions(), current.sourceId, 'required'))}
    <div id="publish-object-field">${publishObjectField([])}</div>
    <div class="full" id="publish-columns"></div>
    ${field('单次最多返回行数', input('endpointMaxRows', current.maxRows ?? 100, 'type="number" min="1" max="200" required'))}
    <label class="check-field"><input type="checkbox" name="endpointEnabled" ${current.enabled ? 'checked' : ''}>启用接口</label>
    <p class="inline-error full" role="alert" hidden></p>
    <div class="dialog-actions full">${cancelButton()}<button type="submit" class="button">保存接口</button></div>
  </form>`, true);
  const form = editor.querySelector('#endpoint-form');
  if (current.sourceId) loadPublishObjects(form, selected, current);
}

function publishObjectField(objects, selected = '') {
  const choices = [['', '选择表或视图'], ...objects.map((object, index) => [index, `${objectLabel(object)} · ${objectKinds[object.kind] ?? object.kind}`])];
  return field('数据对象', select('publishObject', choices, selected, `required ${objects.length ? '' : 'disabled'}`));
}

async function loadPublishObjects(form, selected, current = {}) {
  const sourceId = form.elements.publishSource.value;
  const objectField = form.querySelector('#publish-object-field');
  const columnField = form.querySelector('#publish-columns');
  const loadId = Symbol();
  form.publishLoad = loadId;
  form.publishObjects = [];
  objectField.innerHTML = publishObjectField([]);
  columnField.innerHTML = '';
  inlineError(form);
  if (!sourceId) return;
  objectField.setAttribute('aria-busy', 'true');
  try {
    const { objects } = await api(`${dataPath(sourceId)}/objects`);
    if (!form.isConnected || form.publishLoad !== loadId) return;
    form.publishObjects = objects;
    const index = selected ? objects.findIndex(({ name, schema }) => name === selected.name && schema === selected.schema) : -1;
    objectField.innerHTML = publishObjectField(objects, index < 0 ? '' : index);
    if (index >= 0) await loadPublishColumns(form, current);
    else if (!objects.length) inlineError(form, '此数据源没有可发布的表或视图。');
    else if (selected) inlineError(form, '原表或视图不可用。请选择可用的数据对象。');
  } catch (error) {
    if (form.isConnected && form.publishLoad === loadId) inlineError(form, error.message);
  } finally {
    if (form.publishLoad === loadId) objectField.removeAttribute('aria-busy');
  }
}

async function loadPublishColumns(form, current = {}) {
  const object = form.publishObjects?.[form.elements.publishObject.value];
  const container = form.querySelector('#publish-columns');
  const loadId = Symbol();
  form.publishColumnLoad = loadId;
  form.publishColumns = undefined;
  container.innerHTML = '';
  inlineError(form);
  if (!object) return;
  const sourceId = form.elements.publishSource.value;
  const currentRequest = () => form.isConnected && form.publishColumnLoad === loadId && form.elements.publishSource.value === sourceId
    && form.publishObjects?.[form.elements.publishObject.value] === object;
  container.setAttribute('aria-busy', 'true');
  try {
    const { columns } = await loadColumns(sourceId, object);
    if (!currentRequest()) return;
    form.publishColumns = columns;
    const selectedColumns = new Set(current.columns ?? []);
    const filterColumns = new Set(current.filters ?? []);
    const rows = columns.map(({ name, dataType }) => `<tr>
      <td><code>${escape(name)}</code><span class="subline">${escape(dataType)}</span></td>
      <td><input type="checkbox" name="publishColumn" value="${escape(name)}" aria-label="${escape(`返回 ${name}`)}" ${selectedColumns.has(name) ? 'checked' : ''}></td>
      <td><input type="checkbox" name="publishFilter" value="${escape(name)}" aria-label="${escape(`允许筛选 ${name}`)}" ${filterColumns.has(name) ? 'checked' : ''} ${selectedColumns.has(name) ? '' : 'disabled'}></td>
    </tr>`);
    if (!columns.length) {
      inlineError(form, '此对象没有可发布的字段。');
      return;
    }
    container.innerHTML = `<fieldset class="fieldset publish-columns">
      <legend>发布字段</legend><p class="field-hint">勾选接口可以返回的字段，并选择允许调用方等值筛选的字段。</p>
      ${table(['字段', '返回', '允许筛选'], rows)}
    </fieldset><div class="form-grid query-order">
      ${field('固定排序字段', select('publishSort', [['', '默认顺序']], ''))}
      ${field('排序方向', select('publishDirection', [['asc', '升序'], ['desc', '降序']], current.descending ? 'desc' : 'asc'))}
    </div>`;
    updatePublishSelection(form, current.orderBy);
    if ([...selectedColumns].some((name) => !columns.some((column) => column.name === name))) {
      inlineError(form, '对象字段发生变更。请确认新的发布字段。');
    }
  } catch (error) {
    if (currentRequest()) inlineError(form, error.message);
  } finally {
    if (form.publishColumnLoad === loadId) container.removeAttribute('aria-busy');
  }
}

function updatePublishSelection(form, sorting = form.elements.publishSort.value) {
  const columns = new FormData(form).getAll('publishColumn');
  for (const filter of form.querySelectorAll('[name="publishFilter"]')) {
    filter.disabled = !columns.includes(filter.value);
    if (filter.disabled) filter.checked = false;
  }
  const selectSort = form.elements.publishSort;
  selectSort.replaceChildren(new Option('默认顺序', ''), ...columns.map((name) => new Option(name, name)));
  selectSort.value = columns.includes(sorting) ? sorting : '';
  form.elements.publishDirection.disabled = !selectSort.value;
}

function endpointPayload(form) {
  const data = new FormData(form);
  const object = form.publishObjects?.[data.get('publishObject')];
  if (!object || !form.publishColumns) throw new Error('请选择可用的数据对象并读取字段。');
  const sourceId = Number(data.get('publishSource'));
  const previous = endpointItem(form.dataset.id);
  const selected = new Set(data.getAll('publishColumn'));
  const columns = previous?.sourceId === sourceId && previous.schema === object.schema && previous.object === object.name
    ? [...previous.columns.filter((name) => selected.delete(name)), ...selected] : [...selected];
  if (!columns.length) throw new Error('至少选择一个发布字段。');
  if (columns.length > maxQueryColumns) throw new Error(`最多选择 ${maxQueryColumns} 个发布字段。`);
  const filters = data.getAll('publishFilter');
  if (filters.length > maxQueryFilters) throw new Error(`最多选择 ${maxQueryFilters} 个筛选字段。`);
  const name = data.get('endpointName').trim();
  if (!name) throw new Error('请填写接口名称。');
  return {
    name, slug: data.get('endpointSlug'), sourceId,
    schema: object.schema, object: object.name, columns, filters,
    orderBy: data.get('publishSort') || null, descending: data.get('publishDirection') === 'desc',
    enabled: data.has('endpointEnabled'), maxRows: Number(data.get('endpointMaxRows')),
  };
}

function endpointItem(id) {
  return endpointState?.endpoints.find((endpoint) => String(endpoint.id) === String(id));
}

function applicationItem(id) {
  return applicationState?.applications.find((app) => String(app.id) === String(id));
}

const maxMetadataFields = 2000;

function metadataItem(id) {
  return metadataState?.standards.find((standard) => String(standard.id) === String(id));
}

function metadataOriginLabel(origin) {
  return origin ? `${origin.sourceName} · ${origin.schema}.${origin.object} · ${objectKinds[origin.kind] ?? origin.kind}` : '手动录入';
}

function metadataRows() {
  const all = metadataState.standards;
  const items = all.filter(({ name, code, description, origin }) => matches(filters.metadata.search, name, code, description, metadataOriginLabel(origin)));
  const rows = items.map(({ id, name, code, origin, fields, updatedAt }) => `<tr><td><strong>${escape(name)}</strong>
      <span class="subline"><code>${escape(code)}</code></span></td>
    <td>${escape(metadataOriginLabel(origin))}</td>
    <td>${formatNumber.format(fields.length)} 项</td><td>${date(updatedAt)}</td>
    <td><div class="cell-actions">${action('查看', 'view-metadata', id)}
      ${can('metadata.manage') ? action('编辑', 'edit-metadata', id) + action('删除', 'delete-metadata', id, 'link danger') : ''}</div></td></tr>`);
  return { items, rows: rows.length ? table(['标准数据集', '来源', '字段数', '更新时间', '操作'], rows)
    : all.length ? empty('没有匹配的标准', '试试其他搜索词。', 'metadata')
    : empty('暂无标准数据集', can('metadata.manage') ? '点击「新建标准数据集」填写字段，或接入数据源后使用「从数据源提取」。' : '已保存的标准数据集会显示在这里。', 'metadata') };
}

function metadataDetails(standard) {
  const { id, code, name, description, origin, fields, updatedAt } = standard;
  const rows = fields.map(({ name, dataType, nullable, description }) => `<tr><td><code>${escape(name)}</code></td>
    <td><code>${escape(dataType)}</code></td><td>${nullable ? '是' : '否'}</td><td>${escape(description || '—')}</td></tr>`);
  dialog(name, `<dl class="endpoint-details"><dt>编码</dt><dd><code>${escape(code)}</code></dd>
    <dt>来源</dt><dd>${escape(metadataOriginLabel(origin))}</dd><dt>更新时间</dt><dd>${date(updatedAt, true)}</dd>
    ${description ? `<dt>说明</dt><dd>${escape(description)}</dd>` : ''}</dl>
    <section class="metadata-field-list" aria-label="标准字段"><h3>字段定义（${formatNumber.format(fields.length)} 项）</h3>
    ${table(['字段', '数据类型', '可为空', '说明'], rows)}</section>
    <div class="dialog-actions">${action('关闭', 'close', '', 'secondary')}${can('metadata.manage') ? action('编辑标准', 'edit-metadata', id, '') : ''}</div>`, true);
}

function metadataFieldRow({ name = '', dataType = '', nullable = false, description = '' } = {}) {
  return `<div class="metadata-edit-row">
    <label><span>字段名</span>${input('columnName', name, 'required maxlength="512" spellcheck="false"')}</label>
    <label><span>数据类型</span>${input('columnType', dataType, 'required maxlength="256" spellcheck="false" placeholder="如 varchar(100)"')}</label>
    <label class="check-field"><input type="checkbox" name="columnNullable" ${nullable ? 'checked' : ''}> 可为空</label>
    ${action('移除', 'remove-metadata-field', '', 'link danger')}
    <label class="metadata-edit-description"><span>字段说明</span>${textarea('columnDescription', description, 'rows="1" maxlength="1000"')}</label>
  </div>`;
}

function readMetadataFields(form) {
  return Array.from(form.querySelectorAll('.metadata-edit-row'), (row) => ({
    name: row.querySelector('[name="columnName"]').value,
    dataType: row.querySelector('[name="columnType"]').value.trim(),
    nullable: row.querySelector('[name="columnNullable"]').checked,
    description: row.querySelector('[name="columnDescription"]').value.trim(),
  }));
}

function updateMetadataFieldCount(form) {
  const count = form.querySelector('#metadata-fields').childElementCount;
  form.querySelector('#metadata-field-count').textContent = `共 ${formatNumber.format(count)} 项`;
  form.querySelector('[data-action="add-metadata-field"]').disabled = count >= maxMetadataFields;
  form.querySelectorAll('[data-action="remove-metadata-field"]').forEach((button) => { button.disabled = count <= 1; });
}

function renderMetadataOrigin(form) {
  const origin = form.metadataOrigin;
  form.querySelector('#metadata-origin').innerHTML = `<span>来源 <strong>${escape(metadataOriginLabel(origin))}</strong></span>
    ${origin ? action('解除关联', 'detach-metadata-origin', '', 'link') : ''}`;
}

function metadataCode(origin) {
  return `${origin.schema}.${origin.object}`.toLowerCase().replace(/[^a-z0-9._-]+/g, '-').replace(/^[^a-z0-9]+/, '').slice(0, 80);
}

function metadataForm(standard, { extract = false, origin, fields } = {}) {
  const current = standard ?? { name: origin?.object, code: origin && metadataCode(origin), origin, fields };
  dialog(standard ? '编辑标准数据集' : '新建标准数据集', `<form id="metadata-form" class="form-grid" data-id="${escape(standard?.id)}">
    <div class="metadata-origin full" id="metadata-origin"></div>
    <details class="options full" id="metadata-extractor" ${extract ? 'open' : ''}><summary>从数据源提取字段</summary>
      <div class="form-grid" id="metadata-picker"></div>
    </details>
    ${field('标准名称', input('name', current.name, `required maxlength="120" ${extract ? '' : 'autofocus'}`))}
    ${field('标准编码', input('code', current.code, 'required maxlength="80" spellcheck="false"'), '字母或数字开头，可包含点、下划线和连字符。')}
    ${field('标准说明', textarea('description', current.description, 'rows="2" maxlength="1000"'), '', true)}
    <fieldset class="fieldset full"><legend>字段定义</legend>
      <div id="metadata-fields">${(current.fields?.length ? current.fields : [{}]).map(metadataFieldRow).join('')}</div>
      <div class="metadata-field-footer">${action('+ 添加字段', 'add-metadata-field', '', 'link')}<small id="metadata-field-count"></small></div>
    </fieldset>
    <p class="inline-error full" role="alert" hidden></p>
    <div class="dialog-actions full">${cancelButton()}<button type="submit" class="button">保存标准</button></div>
  </form>`, true);
  const form = editor.querySelector('#metadata-form');
  form.metadataOrigin = current.origin ?? null;
  renderMetadataOrigin(form);
  updateMetadataFieldCount(form);
  const details = form.querySelector('#metadata-extractor');
  details.addEventListener('toggle', () => {
    if (details.open && !form.metadataSources && !form.metadataSourcesLoading) loadMetadataSources(form);
  });
  if (extract) loadMetadataSources(form);
}

function metadataObjectsField(objects, selected = '') {
  const options = [['', '选择表或视图'], ...objects.map((object, index) => [
    String(index), `${objectLabel(object)} · ${objectKinds[object.kind] ?? object.kind}`,
  ])];
  return field('数据对象', select('metadataObject', options, selected, objects.length ? '' : 'disabled'));
}

async function loadMetadataSources(form) {
  const picker = form.querySelector('#metadata-picker');
  form.metadataSourcesLoading = true;
  picker.innerHTML = '<p class="full muted" role="status">正在读取已保存的数据源…</p>';
  try {
    const { sources } = await api('data/sources');
    if (!form.isConnected) return;
    form.metadataSources = sources;
    if (!sources.length) {
      picker.innerHTML = '<p class="full muted">暂无已保存的数据源，可直接填写标准和字段。</p>';
      return;
    }
    const selected = sources.some(({ id }) => id === form.metadataOrigin?.sourceId) ? form.metadataOrigin.sourceId : '';
    picker.innerHTML = `${field('数据源', select('metadataSource', [['', '选择数据源'], ...sources.map(({ id, name, kind }) => [id, `${name} · ${kinds[kind]?.[0] ?? kind}`])], selected))}
      <div id="metadata-object-picker">${metadataObjectsField([])}</div>
      <div class="metadata-field-footer full"><p class="field-hint">提取会替换下方字段，可在保存前修改。</p>
      ${action('提取字段', 'extract-metadata-fields', '', 'secondary small')}</div>
      <p class="muted full" id="metadata-picker-status" role="status"></p>`;
    picker.querySelector('[data-action="extract-metadata-fields"]').disabled = true;
    if (selected) loadMetadataObjects(form);
    else if (form.querySelector('#metadata-extractor').open &&
      document.activeElement.matches('#metadata-extractor summary, .close-button')) form.elements.metadataSource.focus();
  } catch (error) {
    if (form.isConnected) picker.innerHTML = `<p class="inline-error full" role="alert">${escape(error.message)} ${action('重试', 'reload-metadata-sources')}</p>`;
  } finally {
    form.metadataSourcesLoading = false;
  }
}

async function loadMetadataObjects(form) {
  const source = form.elements.metadataSource.value;
  const objectPicker = form.querySelector('#metadata-object-picker');
  const status = form.querySelector('#metadata-picker-status');
  const button = form.querySelector('[data-action="extract-metadata-fields"]');
  const load = Symbol();
  form.metadataObjectLoad = load;
  form.metadataObjects = [];
  button.disabled = true;
  objectPicker.innerHTML = metadataObjectsField([]);
  status.textContent = source ? '正在读取表和视图…' : '';
  inlineError(form);
  if (!source) return;
  try {
    const { objects } = await api(`${dataPath(source)}/objects`);
    if (!form.isConnected || form.metadataObjectLoad !== load) return;
    const origin = form.metadataOrigin;
    const selected = origin?.sourceId === Number(source) ? objects.findIndex(({ name, schema }) => origin.object === name && origin.schema === schema) : -1;
    form.metadataObjects = objects;
    objectPicker.innerHTML = metadataObjectsField(objects, selected < 0 ? '' : String(selected));
    button.disabled = selected < 0;
    status.textContent = objects.length ? '' : '此数据源没有可提取的表或视图。';
  } catch (error) {
    if (form.isConnected && form.metadataObjectLoad === load) {
      status.innerHTML = `${escape(error.message)} ${action('重试', 'reload-metadata-objects')}`;
    }
  }
}

async function extractMetadataFields(button) {
  const form = button.form;
  const sourceId = Number(form.elements.metadataSource.value);
  const objectId = form.elements.metadataObject.value;
  const source = form.metadataSources.find(({ id }) => id === sourceId);
  const object = form.metadataObjects[objectId];
  if (!source || !object) return;
  const origin = { sourceId, sourceName: source.name, schema: object.schema, object: object.name, kind: object.kind };
  const load = form.metadataObjectLoad;
  const status = form.querySelector('#metadata-picker-status');
  const picker = form.querySelector('#metadata-picker');
  picker.setAttribute('aria-busy', 'true');
  status.textContent = '正在提取字段…';
  inlineError(form);
  await withButton(button, async () => {
    try {
      const result = await loadColumns(sourceId, object);
      if (!form.isConnected || form.metadataObjectLoad !== load || form.elements.metadataObject.value !== objectId) return;
      if (!result.columns.length) throw new Error('此数据对象没有可提取的字段。');
      const descriptions = new Map(readMetadataFields(form).map(({ name, description }) => [name, description]));
      const fields = result.columns.map((column) => ({ ...column, description: column.description || descriptions.get(column.name) }));
      form.metadataOrigin = { ...origin, kind: result.kind ?? origin.kind };
      form.metadataRefreshed = true;
      renderMetadataOrigin(form);
      if (!form.elements.name.value.trim()) form.elements.name.value = origin.object;
      if (!form.elements.code.value.trim()) form.elements.code.value = metadataCode(origin);
      form.querySelector('#metadata-fields').innerHTML = fields.map(metadataFieldRow).join('');
      updateMetadataFieldCount(form);
      status.textContent = `已提取 ${formatNumber.format(fields.length)} 项字段。`;
    } catch (error) {
      if (form.isConnected && form.metadataObjectLoad === load) {
        status.textContent = '';
        inlineError(form, error.message);
      }
    }
  });
  if (form.isConnected) {
    button.disabled = !form.elements.metadataObject.value;
    picker.removeAttribute('aria-busy');
  }
}

function metadataPayload(form) {
  const { name, code, description } = form.elements;
  const fields = readMetadataFields(form);
  const values = { name: name.value.trim(), code: code.value.trim(), description: description.value.trim() };
  if (!values.name) throw new Error('请填写标准名称。');
  if (!/^[a-z0-9][a-z0-9._-]{0,79}$/i.test(values.code)) throw new Error('标准编码需为 1–80 位字母、数字、点、下划线或连字符，并以字母或数字开头。');
  if (!fields.length || fields.some(({ name, dataType }) => !name.trim() || !dataType)) throw new Error('请填写至少一项字段，并为每项填写字段名和数据类型。');
  if (new Set(fields.map(({ name }) => name)).size !== fields.length) throw new Error('字段名称不能重复。');
  return {
    ...values, origin: form.metadataOrigin, fields,
    ...(form.dataset.id && form.metadataRefreshed && form.metadataOrigin ? { refreshOrigin: true } : {}),
  };
}

function mappingLabel(mapping) {
  return mapping.standardName || metadataItem(mapping.standardId)?.name || '标准数据集';
}

function mappingItem(id) {
  return mappingState?.mappings.find((item) => String(item.id) === String(id));
}

function mappingPanel() {
  const mappings = mappingState?.mappings ?? [];
  const rows = mappings.map((mapping) => `<tr>
    <td>${escape(metadataOriginLabel(mapping.origin))}</td><td><strong>${escape(mappingLabel(mapping))}</strong></td>
    <td>${formatNumber.format(mapping.fields.length)} 项</td><td>${date(mapping.updatedAt)}</td>
    <td><div class="cell-actions">${action('查看', 'view-mapping', mapping.id)}
      ${can('metadata.manage') ? action('编辑', 'edit-mapping', mapping.id) + action('删除', 'delete-mapping', mapping.id, 'link danger') : ''}</div></td></tr>`);
  return `<section class="panel mapping-panel" aria-labelledby="mapping-title"><header class="panel-head">
    <h2 id="mapping-title">字段映射</h2>${can('metadata.manage') && metadataState.standards.length ? action('+ 新建映射', 'add-mapping', '', 'secondary small') : ''}</header>
    ${rows.length ? table(['来源数据集', '标准数据集', '已映射字段', '更新时间', '操作'], rows)
      : empty('暂无字段映射', '映射来源字段后，可按标准字段输出查询结果。', 'metadata')}</section>`;
}

function mappingDetails(mapping) {
  const standard = metadataItem(mapping.standardId);
  const sources = new Map(mapping.fields.map(({ sourceField, standardField }) => [standardField, sourceField]));
  const pairs = standard?.fields.map(({ name }) => ({ sourceField: sources.get(name), standardField: name })) ?? mapping.fields;
  const rows = pairs.map(({ sourceField, standardField }) => `<tr><td><code>${escape(standardField)}</code></td><td>${sourceField ? `<code>${escape(sourceField)}</code>` : '空值'}</td></tr>`);
  dialog(`字段映射 · ${mappingLabel(mapping)}`, `<dl class="endpoint-details"><dt>来源</dt><dd>${escape(metadataOriginLabel(mapping.origin))}</dd>
    <dt>标准</dt><dd>${escape(mappingLabel(mapping))}</dd><dt>更新时间</dt><dd>${date(mapping.updatedAt, true)}</dd></dl>
    <section class="metadata-field-list" aria-label="字段映射详情">${table(['标准字段', '来源字段'], rows)}</section>
    <div class="dialog-actions">${action('关闭', 'close', '', 'secondary')}${can('metadata.manage') ? action('编辑映射', 'edit-mapping', mapping.id, '') : ''}</div>`, true);
}

async function mappingForm(button, current, origin = current?.origin) {
  await withButton(button, async () => {
    const [{ sources }, { standards }] = await Promise.all([api('data/sources'), api('metadata')]);
    if (!button.isConnected || !can('metadata.manage')) return;
    if (!sources.length || !standards.length) {
      const message = !sources.length ? '请先添加数据源。' : '请先新建标准数据集，再配置字段映射。';
      dialog('新建字段映射', `<p class="dialog-caption">${message}</p><div class="dialog-actions">${action('关闭', 'close', '', 'secondary')}
        ${sources.length ? action('新建标准', 'add-metadata', '', '') : ''}</div>`);
      return;
    }
    dialog(current ? '编辑字段映射' : '新建字段映射', `<form id="metadata-mapping-form" class="form-grid" data-id="${escape(current?.id)}">
      ${field('来源数据源', select('mapSource', [['', '选择数据源'], ...sources.map(({ id, name }) => [id, name])], origin?.sourceId, 'required'))}
      <div id="mapping-object-picker">${mappingObjectField([])}</div>
      ${field('目标标准', select('mapStandard', [['', '选择标准数据集'], ...standards.map(({ id, name, code }) => [id, `${name} · ${code}`])], current?.standardId, 'required'), '', true)}
      <div id="mapping-fields" class="full mapping-fields"></div>
      <p class="inline-error full" role="alert" hidden></p>
      <div class="dialog-actions full">${cancelButton()}<button type="submit" class="button">保存映射</button></div>
    </form>`, true);
    const form = editor.querySelector('#metadata-mapping-form');
    form.mappingSources = sources;
    form.mappingStandards = standards;
    form.mappingFields = current?.fields ?? [];
    if (form.elements.mapSource.value) loadMappingObjects(form, origin);
    else form.elements.mapSource.focus();
  });
}

function mappingObjectField(objects, selected = '') {
  const options = [['', '选择表或视图'], ...objects.map((object, index) => [
    index, `${objectLabel(object)} · ${objectKinds[object.kind] ?? object.kind}`,
  ])];
  return field('来源表或视图', select('mapObject', options, selected, `required ${objects.length ? '' : 'disabled'}`));
}

async function loadMappingObjects(form, origin) {
  const source = form.elements.mapSource.value;
  const picker = form.querySelector('#mapping-object-picker');
  const request = Symbol();
  form.mappingLoad = request;
  form.mappingObjects = [];
  form.mappingColumns = undefined;
  if (!origin) form.mappingFields = [];
  picker.innerHTML = mappingObjectField([]);
  renderMappingFields(form, source ? '正在读取表和视图…' : '');
  inlineError(form);
  if (!source) return;
  try {
    const { objects } = await api(`${dataPath(source)}/objects`);
    if (!form.isConnected || form.mappingLoad !== request) return;
    form.mappingObjects = objects;
    const index = origin ? objects.findIndex(({ name, schema }) => name === origin.object && schema === origin.schema) : -1;
    picker.innerHTML = mappingObjectField(objects, index >= 0 ? index : '');
    if (index >= 0) await loadMappingColumns(form);
    else renderMappingFields(form, objects.length ? '' : '此数据源没有可映射的表或视图。');
  } catch (error) {
    if (form.isConnected && form.mappingLoad === request) {
      renderMappingFields(form);
      inlineError(form, error.message);
    }
  }
}

function mappingOrigin(form) {
  const sourceId = Number(form.elements.mapSource.value);
  const source = form.mappingSources.find((source) => source.id === sourceId);
  const object = form.mappingObjects[form.elements.mapObject.value];
  if (!source || !object) return null;
  return { sourceId, sourceName: source.name, schema: object.schema, object: object.name, kind: object.kind };
}

async function loadMappingColumns(form) {
  const origin = mappingOrigin(form);
  form.mappingColumns = undefined;
  inlineError(form);
  renderMappingFields(form, origin ? '正在读取源字段…' : '');
  const request = Symbol();
  form.mappingLoad = request;
  if (!origin) return;
  try {
    const result = await loadColumns(origin.sourceId, { schema: origin.schema, name: origin.object });
    if (!form.isConnected || form.mappingLoad !== request) return;
    form.mappingColumns = result.columns;
    renderMappingFields(form);
  } catch (error) {
    if (form.isConnected && form.mappingLoad === request) {
      renderMappingFields(form);
      inlineError(form, error.message);
    }
  }
}

function mappingStandard(form) {
  return form.mappingStandards.find((standard) => String(standard.id) === form.elements.mapStandard.value);
}

function renderMappingFields(form, status) {
  const container = form.querySelector('#mapping-fields');
  const standard = mappingStandard(form);
  form.querySelector('[type="submit"]').disabled = !form.mappingColumns?.length || !standard;
  if (status || !standard || !form.mappingColumns?.length) {
    container.innerHTML = status ? `<p class="muted" role="status">${escape(status)}</p>` : '';
    return;
  }
  const sources = new Map(form.mappingFields.map(({ sourceField, standardField }) => [standardField, sourceField]));
  const options = form.mappingColumns.map(({ name, dataType }) => `<option value="${escape(name)}" label="${escape(dataType)}"></option>`).join('');
  const rows = standard.fields.map(({ name, dataType, nullable }, index) => `<tr><td><code>${escape(name)}</code>
    <span class="subline">${escape(dataType)} · ${nullable ? '可为空' : '必填'}</span></td>
    <td>${input(`mapField${index}`, sources.get(name), `list="mapping-source-fields" spellcheck="false" aria-label="映射到 ${escape(name)}" placeholder="选择或搜索源字段" ${nullable ? '' : 'required'}`)}</td></tr>`);
  container.innerHTML = `<section class="metadata-field-list" aria-label="字段映射设置">
    <div class="metadata-field-footer"><h3>字段对应</h3>${action('自动匹配', 'suggest-metadata-mapping', '', 'secondary small')}</div>
    <p class="field-hint">按字段名称建议对应项。必填标准字段需要映射，未映射的可空字段输出为空值。</p>
    <datalist id="mapping-source-fields">${options}</datalist>
    ${table(['标准字段', '来源字段'], rows)}</section>`;
}

function mappingPayload(form) {
  const origin = mappingOrigin(form);
  const standard = mappingStandard(form);
  if (!origin || !standard || !form.mappingColumns?.length) throw new Error('请选择有效的数据源、表或视图及目标标准。');
  const fields = standard.fields.flatMap(({ name }, index) => {
    const sourceField = form.elements[`mapField${index}`].value;
    return sourceField ? [{ sourceField, standardField: name }] : [];
  });
  if (!fields.length) throw new Error('请至少映射一个字段。');
  const sourceNames = new Set(form.mappingColumns.map(({ name }) => name));
  if (fields.some(({ sourceField }) => !sourceNames.has(sourceField))) throw new Error('请从列表中选择实际存在的源字段。');
  if (new Set(fields.map(({ sourceField }) => sourceField)).size !== fields.length) throw new Error('每个源字段只能映射一次。');
  return { origin, standardId: standard.id, mode: 'manual', fields };
}

async function suggestMapping(button) {
  const form = button.form;
  const origin = mappingOrigin(form);
  const standardId = mappingStandard(form)?.id;
  const request = form.mappingLoad;
  inlineError(form);
  await withButton(button, async () => {
    try {
      const { fields } = await api('metadata/mappings/suggest', 'POST', { origin, standardId });
      if (!form.isConnected || form.mappingLoad !== request || mappingStandard(form)?.id !== standardId) return;
      form.mappingFields = fields;
      renderMappingFields(form);
      form.querySelector('[data-action="suggest-metadata-mapping"]').focus();
      notify(fields.length ? `已匹配 ${formatNumber.format(fields.length)} 项，请核对后保存` : '没有找到可自动匹配的字段。');
    } catch (error) { if (form.isConnected) inlineError(form, error.message); }
  });
}

function applicationFilters(filter) {
  const orgs = [['', '全部机构'], ...applicationState.organizations.map(({ id, name }) => [id, name])];
  const endpoints = [['', '全部接口'], ...applicationState.endpoints.map(({ id, name }) => [id, name])];
  return `${select('org', orgs, filter.org ?? '', 'aria-label="机构筛选"')}
    ${select('endpoint', endpoints, filter.endpoint ?? '', 'aria-label="授权接口筛选"')}`;
}

function applicationAssignment() {
  const endpoint = applicationState.endpoints.find(({ id }) => id === filters.apps.assign);
  if (!endpoint) return '';
  return `<div class="application-assignment"><p>为 <strong>${escape(endpoint.name)}</strong> 分配应用。请选择要编辑的应用，或新建应用。</p>
    ${action('取消选择', 'clear-app-assignment', '', 'link')}</div>`;
}

function applicationRows() {
  const { applications, organizations, endpoints } = applicationState;
  const { search, org, endpoint } = filters.apps;
  const orgNames = new Map(organizations.map(({ id, name }) => [id, name]));
  const endpointsById = new Map(endpoints.map((endpoint) => [endpoint.id, endpoint]));
  const items = applications.filter((app) => (!org || String(app.orgId) === org)
    && (!endpoint || app.endpointIds.some((id) => String(id) === endpoint))
    && matches(search, app.name, app.clientId, app.description, orgNames.get(app.orgId)));
  const rows = items.map((app) => {
    const { id, name, clientId, orgId, enabled, description, endpointIds } = app;
    const canActivate = !endpointIds.length || can('apps.grant');
    const assigned = endpointIds.map((id) => endpointsById.get(id)).filter(Boolean);
    const operations = can('apps.manage') ? [
      canActivate ? action('编辑', 'edit-app', id) : '',
      enabled || canActivate ? action(enabled ? '停用' : '启用', 'toggle-app', id) : '',
      can('apps.grant') ? action('轮换应用密钥', 'rotate-app', id) : '',
      action('删除', 'delete-app', id, 'link danger'),
    ].join('') : '';
    return `<tr><td><strong>${escape(name)}</strong>${description ? `<span class="subline">${escape(description)}</span>` : ''}</td>
      <td>${escape(orgNames.get(orgId) ?? '—')}</td><td><code>${escape(clientId)}</code></td>
      <td><div class="app-tags">${assigned.map(({ name, enabled }) => `<span class="tag${enabled ? ' success' : ''}">${escape(name)}${enabled ? '' : ' · 停用'}</span>`).join('') || '未授权'}</div></td>
      <td><span class="tag${enabled ? ' success' : ''}">${enabled ? '已启用' : '已停用'}</span></td>
      <td><div class="cell-actions">${operations || '—'}</div></td></tr>`;
  });
  let none = '可创建应用并分配接口。';
  if (!organizations.length) none = '请先创建所属机构。';
  else if (!can('apps.manage') || !can('apps.grant')) none = '已创建的机构应用会显示在这里。';
  return { items, rows: rows.length ? table(['应用', '所属机构', 'Client ID', '授权接口', '状态', '操作'], rows)
    : applications.length ? empty('没有匹配的应用', '试试其他搜索词或筛选条件。', 'apps')
    : empty('暂无应用', none, 'apps') };
}

function applicationForm(app) {
  const current = app ?? {};
  const selected = new Set(current.endpointIds ?? []);
  if (filters.apps.assign && can('apps.grant')) selected.add(filters.apps.assign);
  const readOnlyGrants = !can('apps.grant');
  const canActivate = !readOnlyGrants || !selected.size || current.enabled;
  const endpoints = applicationState.endpoints.map(({ id, name, slug, enabled }) => `<label class="permission-option">
    <input type="checkbox" name="appEndpoint" value="${escape(id)}" ${selected.has(id) ? 'checked' : ''}>
    <span><strong>${escape(name)}${enabled ? '' : ' · 停用'}</strong><small><code>/open/v1/${escape(slug)}</code></small></span></label>`).join('');
  dialog(app ? '编辑应用' : '新建应用', `<form id="application-form" class="form-grid" data-id="${escape(current.id)}">
    ${field('应用名称', input('appName', current.name, 'required autofocus'))}
    ${field('所属机构', select('appOrg', [['', '选择机构'], ...applicationState.organizations.map(({ id, name }) => [id, name])], current.orgId ?? filters.apps.org ?? '', 'required'))}
    ${field('说明', textarea('appDescription', current.description), '最多 1000 个字符。', true)}
    <fieldset class="fieldset full" ${readOnlyGrants ? 'disabled' : ''}><legend>授权接口</legend>
      ${endpoints ? `<div class="application-endpoints">${endpoints}</div>` : '<p class="field-hint">暂无可授权的接口。</p>'}
      ${readOnlyGrants ? '<p class="field-hint">分配接口需要应用授权权限。</p>' : ''}
    </fieldset>
    <label class="check-field full"><input type="checkbox" name="appEnabled" ${current.enabled ? 'checked' : ''} ${canActivate ? '' : 'disabled'}>启用应用</label>
    <p class="inline-error full" role="alert" hidden></p>
    <div class="dialog-actions full">${cancelButton()}<button type="submit" class="button">保存应用</button></div>
  </form>`, true);
}

function applicationPayload(form) {
  const data = new FormData(form);
  const name = data.get('appName').trim();
  const description = data.get('appDescription').trim();
  if (!name || [...name].length > 120) throw new Error('应用名称需为 1–120 个字符。');
  if ([...description].length > 1000) throw new Error('说明最多 1000 个字符。');
  const current = applicationItem(form.dataset.id);
  return {
    name, description, orgId: Number(data.get('appOrg')),
    endpointIds: can('apps.grant') ? data.getAll('appEndpoint').map(Number) : current?.endpointIds ?? [],
    enabled: data.has('appEnabled'),
  };
}

function applicationCredential({ application, clientSecret, token }) {
  const { name, clientId } = application;
  const credential = token ?? `${clientId}.${clientSecret}`;
  dialog(`应用凭据 · ${name}`, `
    <p class="dialog-caption">Client Secret 仅显示一次。请保存应用令牌，并在调用接口时使用 <code>Authorization: Bearer &lt;clientId&gt;.&lt;clientSecret&gt;</code> 请求头。</p>
    <dl class="endpoint-details">
      <dt>Client ID</dt><dd><code>${escape(clientId)}</code></dd>
      <dt>Client Secret</dt><dd><code>${escape(clientSecret)}</code></dd>
    </dl>
    <pre class="code-block endpoint-token" aria-label="应用令牌" tabindex="0">${escape(credential)}</pre>
    <div class="dialog-actions">${action('复制应用令牌', 'copy', '', 'secondary')}${action('完成', 'close', '', '')}</div>`);
}

function showApplications(filter) {
  filters.apps = { search: '', ...filter };
  if (location.hash === '#apps') render();
  else location.hash = 'apps';
}

function shellArgument(value) {
  return `'${value.replaceAll("'", "'\\''")}'`;
}

function endpointUsage(endpoint) {
  const url = `${location.origin}/open/v1/${encodeURIComponent(endpoint.slug)}`;
  const params = new URLSearchParams({ limit: Math.min(endpoint.maxRows, 20), offset: 0 });
  const exampleFilter = endpoint.filters[0];
  if (exampleFilter) params.set(`filter.${exampleFilter}`, '示例值');
  const example = `curl --get ${shellArgument(`${url}?${params}`)} \\\n  --header 'Authorization: Bearer CLIENT_ID.CLIENT_SECRET'`;
  dialog(`调用说明 · ${endpoint.name}`, `
    <p class="dialog-caption">${endpoint.enabled ? '使用已授权且启用的应用凭据发起 GET 请求。' : '接口当前停用。启用后可用已授权的应用凭据发起 GET 请求。'} 通过 HTTPS 代理访问时，使用代理地址。</p>
    ${endpoint.legacyTokenEnabled ? '<p class="dialog-caption">此接口仍接受旧密钥。迁移应用调用方后，可在接口列表中停用旧密钥。</p>' : ''}
    <dl class="endpoint-details">
      <dt>请求地址</dt><dd><code>${escape(url)}</code></dd>
      <dt>返回字段</dt><dd>${endpoint.columns.map((name) => `<code>${escape(name)}</code>`).join('、')}</dd>
      <dt>筛选参数</dt><dd>${endpoint.filters.length ? endpoint.filters.map((name) => `<code>${escape(`filter.${name}`)}</code>`).join('、') : '无'}</dd>
      <dt>分页参数</dt><dd><code>limit</code> 每页最多 ${endpoint.maxRows} 行，<code>offset</code> 从 0 开始。</dd>
      <dt>响应字段</dt><dd><code>columns</code>、<code>rows</code>、<code>hasMore</code>、<code>limit</code>、<code>offset</code></dd>
    </dl>
    <pre class="code-block" tabindex="0">${escape(example)}</pre>
    <div class="dialog-actions">${action('复制命令', 'copy', '', 'secondary')}${action('关闭', 'close', '', '')}</div>`, true);
}

function endpointToken(endpoint, token) {
  dialog(`旧接口密钥 · ${endpoint.name}`, `
    <p class="dialog-caption">旧密钥仅在此处显示一次。应用调用方可换用应用凭据。</p>
    <pre class="code-block endpoint-token" aria-label="旧接口密钥" tabindex="0">${escape(token)}</pre>
    <div class="dialog-actions">${action('复制密钥', 'copy', '', 'secondary')}${action('完成', 'close', '', '')}</div>`);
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
  const child = document.querySelector('.nav-child');
  child.classList.toggle('nav-child-only', !can('organizations.view'));
  document.querySelector('.nav-parent-label').hidden = can('organizations.view') || !can('apps.view');
  document.querySelector('.nav-branch').hidden = !can('organizations.view') && !can('apps.view');
  if (page && location.hash !== `#${page}`) history.replaceState(null, '', `#${page}`);
  const [title, description] = pages[page] ?? ['工作台', '当前账号尚未分配可查看的页面。'];
  document.title = `${title} · 数据中台`;
  document.querySelector('#current-page').textContent = title;
  const activeLink = sidebar.querySelector(`[data-page="${page}"]`);
  document.querySelector('#current-group').textContent = activeLink?.closest('.nav-group')?.querySelector('p').textContent ?? '工作台';
  for (const link of sidebar.querySelectorAll('[data-page]')) {
    link.hidden = !can(`${link.dataset.page}.view`);
    if (link.dataset.page === page) link.setAttribute('aria-current', 'page');
    else link.removeAttribute('aria-current');
  }
  for (const group of sidebar.querySelectorAll('.nav-group')) group.hidden = !group.querySelector('[data-page]:not([hidden])');
  let pageActions = '';
  if (snapshot && can('sources.manage') && (page === 'sources' || page === 'overview' && can('sources.view') && snapshot.sources.length === 0)) pageActions = action('+ 新增数据源', 'add-source', '', '');
  if (snapshot && can('jobs.manage') && (page === 'jobs' || page === 'overview' && can('jobs.view') && snapshot.sources.length > 0)) pageActions = action('+ 新建任务', 'add-job', '', '');
  if (accessState && createAccess[page] && can(`${page}.manage`)) pageActions = action(`+ ${createAccess[page]}`, 'add-access', page, '');
  if (accessState && page === 'permissions' && can('permissions.manage')) pageActions = action('+ 新建权限', 'add-permission-item', '', '');
  if (page === 'organizations' && can('apps.view')) pageActions = action('应用管理', 'apps-by-org', '', 'secondary') + pageActions;
  if (page === 'apis' && sourceDirectory?.length && can('apis.manage')) pageActions = action('+ 新建接口', 'add-endpoint', '', '');
  if (page === 'apps' && applicationState?.organizations.length && can('apps.manage') && can('apps.grant')) pageActions = action('+ 新建应用', 'add-app', '', '');
  if (page === 'metadata' && can('metadata.manage')) pageActions = action('从数据源提取', 'import-metadata', '', 'secondary') + action('+ 新建标准数据集', 'add-metadata', '', '');
  const error = workspaceError ? `<div class="panel workspace-error" role="alert">读取工作区失败。${escape(workspaceError)}</div>` : '';
  const ready = { data: sourceDirectory, apis: endpointState, apps: applicationState, metadata: metadataState }[page] ?? (accessPages.includes(page) ? accessState : syncPages.includes(page) ? snapshot : undefined);
  let content = '';
  if (!page) content = `<section class="panel">${empty('暂无可访问的页面', '请联系管理员分配角色。', 'permissions')}</section>`;
  else if (ready) content = page === 'overview' ? overview() : page === 'permissions' ? permissionsPage() : page === 'data' ? browsingPage() : page === 'metadata' ? listPage(page) + mappingPanel() : listPage(page);
  else if (!error) content = '<div class="panel loading" role="status">正在读取工作区…</div>';
  const active = document.activeElement;
  const filterName = main.contains(active) && active.matches('.filters [name]') ? active.name : null;
  const actionName = main.contains(active) ? active.dataset.action : null;
  const actionId = actionName ? active.dataset.id : null;
  main.setAttribute('aria-busy', String(Boolean(page && !ready && !error)));
  main.innerHTML = `<section class="page-head"><div><h1>${title}</h1><p>${description}</p></div>${pageActions ? `<div class="page-actions">${pageActions}</div>` : ''}</section>${error}<div>${content}</div>`;
  if (page === 'data') {
    const queryForm = main.querySelector('#browse-query');
    if (queryForm) applyBrowseMapping(queryForm);
  }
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
  const error = container.querySelector('.inline-error:not(.metadata-message)');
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

function permissionItemForm(item) {
  const current = item ?? {};
  const builtins = (accessState.permissions ?? []).filter(({ id, builtin }) => builtin !== false && can(id));
  dialog(item ? '编辑权限' : '新建权限', `<form id="permission-item-form" class="form-grid" data-id="${escape(current.id)}">
    ${field('权限名称', input('name', current.name, 'required autofocus'))}
    ${field('所属分组', input('group', current.group, 'required'))}
    ${field('权限标识', input('slug', current.id?.slice('custom.'.length), `required pattern="[a-z0-9]+(?:-[a-z0-9]+)*" maxlength="64" spellcheck="false" ${item ? 'readonly' : ''}`), '由小写字母和数字组成，可用连字符分隔。系统会添加 custom. 前缀。', true)}
    ${field('说明', textarea('description', current.description, 'rows="3"'), '选填，最多 1000 个字符。', true)}
    <fieldset class="fieldset full"><legend>包含的功能权限</legend><div class="permission-options">${permissionOptions(builtins, current.grants ?? [])}</div></fieldset>
    <p class="inline-error full" role="alert" hidden></p>
    <div class="dialog-actions full">${cancelButton()}<button type="submit" class="button">保存权限</button></div>
  </form>`, true);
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
  return `<fieldset class="fieldset" data-endpoint="${role}"><legend>${label}</legend><div class="form-grid">
    ${field('数据源', select(`${role}Id`, datasourceOptions, job[`${role}Id`], 'required'), '', true)}
    <div class="full metadata-field">${field('表名', input(`${role}Table`, job[`${role}Table`], 'required maxlength="512" placeholder="例如 public.users" spellcheck="false"'))}${action('加载表', 'load-tables', role, 'secondary small')}</div>
    <details class="full table-picker" hidden><summary>表列表</summary>
      ${field('搜索表', input(`${role}TableSearch`, '', 'type="search" data-table-search placeholder="输入表名或备注" autocomplete="off"'))}
      <p class="count" role="status"></p><ul class="data-object-list" aria-label="${label}表列表"></ul>
    </details>
    ${role === 'target' ? `<div class="full metadata-object-actions">${action('立即按读取表建表', 'create-target-table', '', 'secondary small')}<small>表名留空时沿用读取表名。</small></div>` : ''}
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
  if (tables) {
    const tablePicker = fieldset.querySelector('.table-picker');
    tablePicker.hidden = true;
    tablePicker.open = false;
    tablePicker.tables = [];
    tablePicker.querySelector('ul').replaceChildren();
  }
  metadataMessage(fieldset, '');
}

function filterJobTables(search) {
  const picker = search.closest('.table-picker');
  const tables = picker.tables.filter(({ name, comment }) => matches(search.value, name, name.replace(/["`]/g, ''), comment));
  picker.querySelector('ul').innerHTML = tables.map(({ name, comment }) => `<li>
    <button type="button" class="data-object" data-action="choose-table" data-id="${escape(name)}">
      <span class="data-object-name"><strong>${escape(name)}</strong>${comment ? `<small>${escape(comment)}</small>` : ''}</span>
    </button></li>`).join('');
  picker.querySelector('.count').textContent = tables.length ? `找到 ${tables.length} 张表` : '没有匹配的表。';
}

function chooseJobTable(button, name) {
  const fieldset = button.closest('fieldset');
  const input = button.form.elements[`${fieldset.dataset.endpoint}Table`];
  input.value = name;
  button.closest('.table-picker').open = false;
  resetMetadata(fieldset);
  hidePreview(button.form);
  input.focus();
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
  const current = () => button.isConnected && editor.open && source.value === id
    && (role !== 'source' || !form.elements.querySql.value.trim())
    && (!columns || table.value.trim() === name);
  try {
    const path = columns ? `columns?${new URLSearchParams({ table: name })}` : 'tables';
    const result = await api(`sources/${id}/${path}`, 'GET', undefined, { 'X-DataX-Metadata': '1' });
    if (!current()) return;
    if (columns) {
      const picker = fieldset.querySelector('.column-picker');
      const selected = splitColumns(form.elements[`${role}Columns`].value);
      picker.innerHTML = result.columns.length ? `<div class="column-options">${result.columns.map((name) => `<label><input type="checkbox" name="${role}MetadataColumn" data-column value="${escape(name)}" ${selected.includes(name) ? 'checked' : ''}>${escape(name)}</label>`).join('')}</div>
      <div class="column-actions">${action('全选', 'select-columns', role, 'link')}${action('应用字段', 'apply-columns', role, 'secondary small')}</div>` : '';
      picker.hidden = !result.columns.length;
      metadataMessage(fieldset, result.columns.length ? `找到 ${result.columns.length} 个字段` : '未找到可读取的字段。');
    } else {
      const picker = fieldset.querySelector('.table-picker');
      picker.tables = result.tableDetails ?? result.tables.map((name) => ({ name }));
      picker.hidden = !picker.tables.length;
      picker.open = !picker.hidden;
      metadataMessage(fieldset, picker.hidden ? '未找到可读取的表。' : '');
      if (!picker.hidden) {
        const search = picker.querySelector('input');
        search.value = '';
        filterJobTables(search);
        search.focus();
      }
    }
  } catch (error) {
    if (current()) metadataMessage(fieldset, error.message, true);
  } finally {
    button.disabled = role === 'source' && Boolean(form.elements.querySql.value.trim());
    button.removeAttribute('aria-busy');
  }
}

function createTargetTable(button) {
  const form = button.form;
  const target = button.closest('fieldset');
  const { sourceId, sourceTable, sourceColumns, targetId, targetTable, targetColumns, querySql } = form.elements;
  if (querySql.value.trim()) {
    metadataMessage(target, '按读取表建表需要使用表模式。', true);
    return;
  }
  const missing = [sourceId, sourceTable, targetId].find((field) => !field.value.trim());
  if (missing) {
    metadataMessage(target, '请先选择读取端数据源、读取表和写入端数据源。', true);
    missing.focus();
    return;
  }
  const fields = [sourceId, sourceTable, sourceColumns, targetId, targetTable, targetColumns, querySql]
    .map((field) => [field, field.value]);
  const data = {
    sourceId: Number(sourceId.value), sourceTable: sourceTable.value.trim(),
    sourceColumns: splitColumns(sourceColumns.value), targetTable: targetTable.value.trim(),
  };
  withButton(button, async () => {
    metadataMessage(target, '正在创建写入表…');
    try {
      const result = await api(`sources/${targetId.value}/tables`, 'POST', data, { 'X-DataX-Metadata': '1' });
      const message = `已创建写入表 ${result.table}`;
      if (!form.isConnected || !editor.open) {
        notify(message);
        return;
      }
      if (fields.some(([field, value]) => field.value !== value)) {
        metadataMessage(target, message);
        return;
      }
      sourceTable.value = result.sourceTable;
      sourceColumns.value = result.sourceColumns.join(', ');
      targetColumns.value = result.columns.join(', ');
      targetTable.value = result.table;
      resetMetadata(form.querySelector('[data-endpoint="source"]'));
      resetMetadata(target, true);
      hidePreview(form);
      metadataMessage(target, `${message}，已填入字段映射。`);
    } catch (error) {
      if (form.isConnected && editor.open) metadataMessage(target, error.message, true);
      else notify(error.message, true);
    }
  });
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

main.addEventListener('input', (event) => {
  const field = event.target;
  if (field.name === 'search') renderRows(field);
  if (field.name === 'objectSearch') {
    browsing.search = field.value;
    updateBrowseObjects();
  }
});
main.addEventListener('change', (event) => {
  const field = event.target;
  switch (field.name) {
    case 'status':
    case 'org':
    case 'endpoint':
      renderRows(field);
      break;
    case 'browseSource': selectBrowseSource(Number(field.value)); break;
    case 'objectKind': browsing.kind = field.value; updateBrowseObjects(); break;
    case 'querySort': field.form.elements.queryDirection.disabled = !field.value; break;
    case 'browseMapping': applyBrowseMapping(field.form); break;
  }
});
main.addEventListener('submit', (event) => {
  const form = event.target;
  if (form.id === 'browse-query') {
    event.preventDefault();
    try { runBrowseQuery(event.submitter, browseQuery(form)); }
    catch (error) { inlineError(form, error.message); }
    return;
  }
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
    if (field.hasAttribute('data-table-search')) {
      filterJobTables(field);
      return;
    }
    syncJobMode(form);
    if (!field.hasAttribute('data-column')) hidePreview(form);
    if (field.name === 'querySql' && field.value.trim()) resetMetadata(form.querySelector('[data-endpoint="source"]'), true);
    if (field.name === 'sourceTable' || field.name === 'targetTable') resetMetadata(field.closest('fieldset'));
  }
  if (form?.id === 'source-form') {
    form.querySelector('#source-result').hidden = true;
    if (field.name === 'password' && field.value && form.elements.clearPassword) form.elements.clearPassword.checked = false;
  }
});

editor.addEventListener('keydown', (event) => {
  if (event.key !== 'Enter' || event.isComposing || !event.target.matches('[data-table-search]')) return;
  event.preventDefault();
  event.target.closest('.table-picker').querySelector('[data-action="choose-table"]')?.focus();
});

editor.addEventListener('change', (event) => {
  const field = event.target;
  const form = field.form;
  if (form?.id === 'metadata-form') {
    if (field.name === 'metadataSource') loadMetadataObjects(form);
    if (field.name === 'metadataObject') {
      form.querySelector('[data-action="extract-metadata-fields"]').disabled = !field.value;
      form.querySelector('#metadata-picker-status').textContent = '';
      inlineError(form);
    }
  }
  if (form?.id === 'metadata-mapping-form') {
    if (field.name === 'mapSource') loadMappingObjects(form);
    if (field.name === 'mapObject') {
      form.mappingFields = [];
      loadMappingColumns(form);
    }
    if (field.name === 'mapStandard') {
      form.mappingFields = [];
      inlineError(form);
      renderMappingFields(form);
    }
  }
  if (form?.id === 'endpoint-form') {
    switch (field.name) {
      case 'publishSource': loadPublishObjects(form); break;
      case 'publishObject': loadPublishColumns(form); break;
      case 'publishColumn': updatePublishSelection(form); break;
      case 'publishSort': form.elements.publishDirection.disabled = !field.value; break;
    }
  }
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
  if (!['source-form', 'job-form', 'access-form', 'grant-form', 'endpoint-form', 'application-form', 'permission-item-form', 'metadata-form', 'metadata-mapping-form'].includes(form.id)) return;
  event.preventDefault();
  inlineError(form);
  if (form.id === 'metadata-mapping-form') {
    const id = form.dataset.id;
    withButton(event.submitter, async () => {
      try {
        await api(id ? `metadata/mappings/${id}` : 'metadata/mappings', id ? 'PUT' : 'POST', mappingPayload(form));
        if (form.isConnected) editor.close();
        await afterMutation('字段映射已保存');
      } catch (error) { if (form.isConnected) inlineError(form, error.message); }
    });
    return;
  }
  if (form.id === 'metadata-form') {
    const id = form.dataset.id;
    withButton(event.submitter, async () => {
      try {
        await api(id ? `metadata/${id}` : 'metadata', id ? 'PUT' : 'POST', metadataPayload(form));
        if (form.isConnected) {
          editor.close();
          if (currentPage() === 'data') {
            filters.metadata.search = '';
            location.hash = 'metadata';
          }
        }
        await afterMutation('标准数据集已保存');
      } catch (error) { if (form.isConnected) inlineError(form, error.message); }
    });
    return;
  }
  if (form.id === 'permission-item-form') {
    const values = new FormData(form);
    const grants = values.getAll('permission');
    if (!grants.length) {
      inlineError(form, '请至少选择一项功能权限。');
      form.querySelector('[name="permission"]')?.focus();
      return;
    }
    const id = form.dataset.id;
    const data = { id: id || `custom.${values.get('slug')}`, name: values.get('name').trim(), group: values.get('group').trim(), description: values.get('description').trim(), grants };
    withButton(event.submitter, async () => {
      try {
        await api(`access/permissions${id ? `/${encodeURIComponent(id)}` : ''}`, id ? 'PUT' : 'POST', data);
        if (form.isConnected) editor.close();
        await afterMutation('权限已保存');
      } catch (error) { if (form.isConnected) inlineError(form, error.message); }
    });
    return;
  }
  if (form.id === 'application-form') {
    const id = form.dataset.id;
    withButton(event.submitter, async () => {
      try {
        const result = await api(`apps${id ? `/${id}` : ''}`, id ? 'PUT' : 'POST', applicationPayload(form));
        if (form.isConnected) {
          if (result.clientSecret) applicationCredential(result);
          else editor.close();
        }
        await afterMutation('应用已保存');
      } catch (error) { if (form.isConnected) inlineError(form, error.message); }
    });
    return;
  }
  if (form.id === 'endpoint-form') {
    const id = form.dataset.id;
    withButton(event.submitter, async () => {
      try {
        await api(`data/endpoints${id ? `/${id}` : ''}`, id ? 'PUT' : 'POST', endpointPayload(form));
        if (form.isConnected) editor.close();
        await afterMutation('接口已保存');
      } catch (error) { if (form.isConnected) inlineError(form, error.message); }
    });
    return;
  }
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
  'add-metadata': () => metadataForm(),
  'import-metadata': () => metadataForm(undefined, { extract: true }),
  'view-metadata': (_, id) => {
    const standard = metadataItem(id);
    if (standard) metadataDetails(standard);
  },
  'edit-metadata': (_, id) => {
    const standard = metadataItem(id);
    if (standard) metadataForm(standard);
  },
  'delete-metadata': (_, id) => {
    const standard = metadataItem(id);
    if (!standard) return;
    confirmDialog('删除标准数据集', `删除「${standard.name}」？`, '删除', async () => {
      await api(`metadata/${id}`, 'DELETE');
      editor.close();
      await afterMutation('标准数据集已删除');
    });
  },
  'standardize-object': () => {
    const { sourceId, object, columns } = browsing;
    const source = sourceDirectory?.find(({ id }) => id === sourceId);
    if (!source || !object || !columns?.length) return;
    const origin = { sourceId, sourceName: source.name, schema: object.schema, object: object.name, kind: object.kind };
    metadataForm(undefined, { origin, fields: columns });
  },
  'add-metadata-field': (button) => {
    const form = button.form;
    const fields = form.querySelector('#metadata-fields');
    if (fields.childElementCount >= maxMetadataFields) return;
    fields.insertAdjacentHTML('beforeend', metadataFieldRow());
    updateMetadataFieldCount(form);
    fields.lastElementChild.querySelector('input').focus();
  },
  'remove-metadata-field': (button) => {
    const form = button.form;
    const row = button.closest('.metadata-edit-row');
    const neighbor = row.nextElementSibling ?? row.previousElementSibling;
    row.remove();
    updateMetadataFieldCount(form);
    neighbor?.querySelector('[name="columnName"]').focus();
  },
  'detach-metadata-origin': (button) => {
    const form = button.form;
    form.metadataOrigin = null;
    form.metadataRefreshed = false;
    renderMetadataOrigin(form);
    form.querySelector('#metadata-extractor summary').focus();
  },
  'reload-metadata-sources': (button) => loadMetadataSources(button.form),
  'reload-metadata-objects': (button) => loadMetadataObjects(button.form),
  'extract-metadata-fields': (button) => extractMetadataFields(button),
  'add-mapping': (button) => mappingForm(button),
  'view-mapping': (_, id) => {
    const mapping = mappingItem(id);
    if (mapping) mappingDetails(mapping);
  },
  'edit-mapping': (button, id) => {
    const mapping = mappingItem(id);
    if (mapping) mappingForm(button, mapping);
  },
  'delete-mapping': (_, id) => {
    const mapping = mappingItem(id);
    if (!mapping) return;
    confirmDialog('删除字段映射', `移除「${metadataOriginLabel(mapping.origin)}」到「${mappingLabel(mapping)}」的映射？`, '删除', async () => {
      await api(`metadata/mappings/${id}`, 'DELETE');
      editor.close();
      await afterMutation('字段映射已删除');
    });
  },
  'map-browse-object': (button) => {
    const { sourceId, object } = browsing;
    const source = sourceDirectory?.find(({ id }) => id === sourceId);
    if (!source || !object) return;
    const origin = { sourceId, sourceName: source.name, schema: object.schema, object: object.name, kind: object.kind };
    return mappingForm(button, mappingsForBrowse()[0], origin);
  },
  'suggest-metadata-mapping': (button) => suggestMapping(button),
  'jump-role-grants': () => main.querySelector('.role-grants')?.focus(),
  'retry-auth': () => refresh(),
  'apps-by-org': (_, id) => showApplications({ org: id }),
  'apps-by-endpoint': (_, id) => showApplications({ endpoint: id }),
  'apps-assign-endpoint': (_, id) => showApplications({ assign: Number(id) }),
  'clear-app-assignment': () => {
    delete filters.apps.assign;
    render();
    main.querySelector('[name="search"]')?.focus();
  },
  'add-app': () => applicationForm(),
  'edit-app': (_, id) => {
    const app = applicationItem(id);
    if (app) applicationForm(app);
  },
  'toggle-app': (button, id) => withButton(button, async () => {
    const app = applicationItem(id);
    if (!app) return;
    const { name, description, orgId, endpointIds, enabled } = app;
    await api(`apps/${id}`, 'PUT', { name, description, orgId, endpointIds, enabled: !enabled });
    await afterMutation(enabled ? '应用已停用' : '应用已启用');
  }),
  'rotate-app': (_, id) => {
    const app = applicationItem(id);
    if (!app) return;
    confirmDialog('轮换应用密钥', `为「${app.name}」生成新密钥？旧应用令牌将立即失效。`, '轮换应用密钥', async () => {
      const form = editor.querySelector('#confirm-form');
      const rotated = await api(`apps/${id}/secret`, 'POST', {});
      if (form?.isConnected && editor.open) applicationCredential(rotated);
      await afterMutation('应用密钥已轮换');
    });
  },
  'delete-app': (_, id) => {
    const app = applicationItem(id);
    if (!app) return;
    confirmDialog('删除应用', `删除「${app.name}」？该应用将失去所有接口访问权限。`, '删除应用', async () => {
      await api(`apps/${id}`, 'DELETE');
      editor.close();
      await afterMutation('应用已删除');
    });
  },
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
  'add-permission-item': () => permissionItemForm(),
  'edit-permission-item': (_, id) => {
    const item = accessItem('permissions', id);
    if (item?.builtin === false) permissionItemForm(item);
  },
  'delete-permission-item': (_, id) => {
    const item = accessItem('permissions', id);
    if (item?.builtin !== false) return;
    confirmDialog('删除权限', `删除「${item.name}」？如有角色使用该权限，请先在角色授权中移除。`, '删除', async () => {
      await api(`access/permissions/${encodeURIComponent(id)}`, 'DELETE');
      editor.close();
      await afterMutation('权限已删除');
    });
  },
  'reload-catalog': () => selectBrowseSource(browsing.sourceId),
  'browse-object': (_, index) => selectBrowseObject(Number(index)),
  'add-browse-filter': (button) => addBrowseFilter(button),
  'remove-browse-filter': (button) => {
    const form = button.form;
    button.closest('.query-filter-row').remove();
    form.querySelector('[data-action="add-browse-filter"]').focus();
  },
  'data-page': (button, direction) => {
    const query = browsing.query;
    if (query) runBrowseQuery(button, { ...query, offset: query.offset + Number(direction) * query.limit });
  },
  'publish-object': (button) => {
    const { object, sourceId } = browsing;
    const data = new FormData(button.form);
    endpointForm({
      name: object.name, sourceId, schema: object.schema, object: object.name,
      columns: data.getAll('queryColumn'), orderBy: data.get('querySort'), descending: data.get('queryDirection') === 'desc',
    });
  },
  'add-endpoint': () => endpointForm(),
  'edit-endpoint': (_, id) => { const endpoint = endpointItem(id); if (endpoint) endpointForm(endpoint); },
  'endpoint-usage': (_, id) => { const endpoint = endpointItem(id); if (endpoint) endpointUsage(endpoint); },
  'delete-endpoint': (_, id) => {
    const endpoint = endpointItem(id);
    if (!endpoint) return;
    confirmDialog('删除接口', `删除「${endpoint.name}」？应用将失去此接口的访问权限。`, '删除接口', async () => {
      await api(`data/endpoints/${id}`, 'DELETE');
      editor.close();
      await afterMutation('接口已删除');
    });
  },
  'toggle-endpoint': (button, id) => withButton(button, async () => {
    const endpoint = endpointItem(id);
    if (!endpoint) return;
    const { id: endpointId, legacyTokenEnabled, applications, ...definition } = endpoint;
    await api(`data/endpoints/${endpointId}`, 'PUT', { ...definition, enabled: !endpoint.enabled });
    await afterMutation(endpoint.enabled ? '接口已停用' : '接口已启用');
  }),
  'rotate-endpoint': (_, id) => {
    const endpoint = endpointItem(id);
    if (!endpoint) return;
    confirmDialog('轮换旧接口密钥', `为「${endpoint.name}」生成替代密钥？当前旧密钥将立即失效。`, '轮换旧密钥', async () => {
      const form = editor.querySelector('#confirm-form');
      const rotated = await api(`data/endpoints/${id}/token`, 'POST', {});
      if (form?.isConnected && editor.open) endpointToken(rotated.endpoint, rotated.token);
      await afterMutation('接口密钥已轮换');
    });
  },
  'revoke-endpoint-token': (_, id) => {
    const endpoint = endpointItem(id);
    if (!endpoint) return;
    confirmDialog('停用旧接口密钥', `永久关闭「${endpoint.name}」的旧密钥认证？使用旧密钥的调用方需要改用已授权的应用凭据。`, '永久停用旧密钥', async () => {
      await api(`data/endpoints/${id}/token`, 'DELETE');
      editor.close();
      await afterMutation('旧接口密钥已停用');
    });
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
  'choose-table': chooseJobTable,
  'load-columns': (button) => loadMetadata(button, true),
  'create-target-table': (button) => createTargetTable(button),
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
