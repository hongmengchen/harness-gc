import { invoke } from '../api'
import type { GcState, GcTarget, GcStateScan, GcStateExecution } from '../api/client'

const byId = (id: string) => document.getElementById(id)!
const category = byId('category') as HTMLSelectElement
const root = byId('root') as HTMLInputElement
const content = byId('content')
const footer = document.querySelector('footer')!
const selected = new Set<string>()
const busy: Record<string, string> = { scanning: '正在扫描', planning: '正在复核清理范围', applying: '正在清理，请保持 HD 运行' }
const actions: Record<string, string> = { artifact_only: '仅清产物', remove_cache: '清理缓存', remove_worktree: '注销工作树', prune_metadata: '清理失效注册', audit_only: '仅审计' }
const labels: Record<string, string> = {
  eligible: '可清理', blocked: '已阻止', unknown: '待核实', report_only: '仅审计', planned: '待确认',
  removed: '已移除', recycled: '已回收', partial: '部分完成', failed: '失败',
  safe_subset: '仅含安全子集', shared_links: '共享硬链接', dirty: '有本地改动', unmerged_commits: '未合并提交',
  unpushed_commits: '未推送提交', unreachable_head: '提交不可达', protected_path: '受保护配置',
  sensitive_ignored_file: '敏感文件', active_process: '进程使用中', file_in_use: '文件占用', too_recent: '近期活跃',
  missing_upstream: '上游缺失', worktree_locked: '工作树已锁定', no_artifacts: '无构建产物',
  nested_repository: '嵌套仓库', tracked_artifact: '包含跟踪文件', broken_git_pointer: 'Git 指针失效',
  verify_regenerable: '未确认可再生', reparse_point: '已跳过链接', detached_head: '分离 HEAD',
  unregistered_worktree: '未注册工作树', env_template: '环境模板', prune_scope_mismatch: '会影响其他失效记录',
}
const modes: Record<string,string> = {trash:'移入回收站',permanent:'永久删除',worktree:'完整注销工作树',prune:'清理失效注册'}
let mode = 'trash'
let timer = 0
let pending = false
let phase = ''
let visible = true
let query = ''
let eligibleOnly = false

function el<K extends keyof HTMLElementTagNameMap>(tag: K, text = '', cls = '') {
  const node = document.createElement(tag)
  node.textContent = text
  if (cls) node.className = cls
  return node
}
function button(text: string, click: () => void, cls = '') {
  const node = el('button', text, cls)
  node.type = 'button'
  node.onclick = click
  return node
}
function size(bytes: number) {
  const power = Math.max(0, Math.min(4, Math.floor(Math.log(Math.max(1, bytes)) / Math.log(1024))))
  return (bytes / 1024 ** power).toLocaleString('zh-CN', { maximumFractionDigits: 2 }) + ' ' + ['B','KiB','MiB','GiB','TiB'][power]
}
function reasons(codes: string[]) { return codes.map(c => labels[c] ?? c).join(' · ') }
function note(msg: string) {
  byId('alert').hidden = !msg
  byId('alert').textContent = msg
}
function summary(items: string[][], cls = 'stats') {
  const bar = el('div', '', cls)
  for (const [title,value] of items) {
    const item = el('div')
    item.append(el('small',title),el('strong',value))
    bar.append(item)
  }
  content.append(bar)
}
function actionFor(target: GcTarget) {
  if (mode === 'worktree') return target.actions.find(a => a.action === 'remove_worktree')
  if (mode === 'prune') return target.actions.find(a => a.action === 'prune_metadata')
  return target.actions.find(a => ['artifact_only','remove_cache','audit_only'].includes(a.action))
}
function results(scan: GcStateScan) {
  const totals = scan.summary
  summary([['扫描目标', String(totals.total_targets)], ['逻辑占用',size(totals.total_size.logical_bytes)], ['默认可释放',size(totals.reclaimable_default.exclusive_bytes)]])
  if (!scan.complete) note(['扫描不完整，暂停清理。', ...scan.issues.slice(0,3)].join(' '))
  const filters=el('div','','bar')
  const search=el('input')
  search.type='search'
  search.placeholder='搜索路径或规则'
  search.value=query
  const select=el('select')
  select.ariaLabel='清理方式'
  for (const [key,name] of Object.entries(modes)) select.add(new Option(name,key))
  select.value=mode
  const only=el('input')
  only.type='checkbox'
  only.checked=eligibleOnly
  const filter=el('label')
  filter.append(only,' 仅可清理')
  filters.append(search,filter,select)
  const list=el('div','','list')
  const count=el('strong')
  const preview=button('预览清单',()=>request(()=>invoke('preview',[...selected],mode)),'primary')
  const clear=button('清空选择',()=>{selected.clear();draw()})
  footer.append(count,clear,preview)
  footer.hidden=false
  const update=()=>{
    count.textContent='已选 '+selected.size+' 项'
    clear.disabled=preview.disabled=!selected.size || !scan.complete
  }
  const draw=()=>{
    const rows=document.createDocumentFragment()
    for(const target of scan.targets){
      const action=actionFor(target)
      if (!action || (eligibleOnly && action.status!=='eligible') || !(target.path+' '+target.rule).toLowerCase().includes(query.toLowerCase())) continue
      const row=el('div','','row')
      const check=el('input')
      check.type='checkbox'
      check.disabled=!scan.complete || action.status!=='eligible'
      check.checked=selected.has(target.id)
      check.ariaLabel=target.path
      check.onchange=()=>{if(check.checked) selected.add(target.id);else selected.delete(target.id);update()}
      const info=el('div')
      const title=el('label',target.path)
      title.onclick=()=>check.click()
      const last=target.last_write ? new Date(target.last_write).toLocaleDateString() : ''
      title.append(el('small',[target.rule,last,actions[action.action],reasons(action.reasons)].filter(Boolean).join(' · ')))
      info.append(title)
      const details=el('details')
      details.append(el('summary','占用和检查详情'),el('p','逻辑 '+size(target.size.logical_bytes)+' · 独占 '+size(target.size.exclusive_bytes)+' · 共享 '+size(target.size.shared_bytes)))
      for(const part of target.artifacts) details.append(el('p',[part.name,size(part.size.exclusive_bytes),labels[part.status],reasons(part.reasons)].filter(Boolean).join(' · ')))
      for(const finding of target.findings) details.append(el('p',[labels[finding.code]??finding.code,finding.relative_path].filter(Boolean).join(' · ')))
      info.append(details)
      const amount=el('div',action.status==='eligible'?size(action.estimate.exclusive_bytes):'—','amount')
      amount.append(el('small',labels[action.status],action.status==='eligible'?'good':''))
      row.append(check,info,amount)
      rows.append(row)
    }
    list.replaceChildren(rows.childElementCount?rows:el('p','当前范围和筛选条件下没有匹配的目标。'))
    update()
  }
  search.oninput=()=>{query=search.value;draw()}
  only.onchange=()=>{eligibleOnly=only.checked;draw()}
  select.onchange=()=>{mode=select.value;selected.clear();draw()}
  content.append(filters,list)
  draw()
}
function execution(state:GcState, report:GcStateExecution){
  const review=state.phase==='review'
  const planned=report.items.filter(item=>item.status==='planned')
  const first=report.items[0]
  const method=first?.strategy ?? (first?.action==='remove_worktree'?'worktree':'prune')
  const trash=method==='trash'
  const count=review?planned.length:report.items.filter(item=>['removed','recycled'].includes(item.status)).length
  content.append(el('h2',review?'核对清理清单':'执行结果'))
  summary([[review?'待执行':'成功',String(count)],['跳过或异常',String(report.items.length-count)],['计划估算',size(report.estimated_bytes)]])
  if(report.issues.length) note(report.issues.join(' '))
  if(review && count) content.append(el('p',trash?'移入回收站后通常仍占磁盘空间，清空对应回收项后释放。':modes[method]+'将绕过回收站，请逐项核对路径。',trash?'':'risk'))
  if(report.recommendations.length) content.append(el('p','含共享硬链接，清理后可按需手动运行 pnpm store prune。'))
  for(const item of report.items){
    const row=el('div','','review')
    row.append(el('strong',labels[item.status]+' · '+actions[item.action]+' · '+size(item.estimated_bytes)),el('div',item.path))
    for(const part of item.approved) if(part.path!==item.path) row.append(el('p',part.path))
    if(item.reasons.length) row.append(el('p',reasons(item.reasons)))
    content.append(row)
  }
  footer.hidden=false
  footer.append(button(review?'返回调整':'返回扫描',()=>request(()=>invoke('dismiss'))))
  const key=state.key
  if(review && key && count && report.complete){
    const confirm=button('确认'+modes[method],()=>request(()=>invoke('apply',key)),trash?'primary':'danger')
    if(!trash){
      const label=el('label')
      const agreed=el('input')
      agreed.type='checkbox'
      confirm.disabled=true
      agreed.onchange=()=>{confirm.disabled=!agreed.checked}
      label.append(agreed,' 我已核对路径和不可恢复操作')
      footer.append(label)
    }
    footer.append(confirm)
  }
}
function progressView(state: GcState) {
  const box = el('div', '', 'progress')
  const bar = el('progress')
  const progress = state.progress
  bar.setAttribute('aria-label', busy[state.phase])
  if (progress) {
    const { stage, entries, elapsed_seconds, completed, total } = progress
    const title = stage === 'discovery' ? '正在查找工作区和缓存'
      : stage === 'accounting' ? '正在汇总硬链接和可回收空间' : '正在统计占用并检查风险'
    const elapsed = Math.floor(elapsed_seconds / 60) + ':' + String(elapsed_seconds % 60).padStart(2, '0')
    const heading = el('div', '', 'line')
    heading.append(el('strong', title), el('span', '已用 ' + elapsed))
    if (total > 0) {
      bar.max = total
      bar.value = completed
      bar.setAttribute('aria-label', '已检查目标')
    }
    const counts = el('div', '', 'line')
    counts.append(el('span', '已检查 ' + entries.toLocaleString('zh-CN') + ' 个文件和目录'))
    if (total > 0) counts.append(el('span', '目标 ' + completed + ' / ' + total))
    box.append(heading, bar, counts)
  } else {
    box.append(bar)
  }
  box.append(el('p', state.phase === 'applying' ? '正在逐项复核并执行已确认的计划。' : '可切换到其他工具，返回时查看结果。'))
  return box
}

function render(state:GcState){
  if(phase!==state.phase) window.scrollTo(0,0)
  phase=state.phase
  byId('phase').textContent=busy[phase] || ''
  byId('options').hidden=!['idle','results'].includes(phase)
  byId('scan').textContent=phase==='results'?'重新扫描':'开始扫描'
  content.replaceChildren()
  footer.hidden=true
  footer.replaceChildren()
  note(state.error || '')
  if(busy[phase]){
    content.append(progressView(state))
  }else if(state.scan) results(state.scan)
  else if(state.execution) execution(state,state.execution)
  else {
    byId('roots').textContent=state.roots?.length?'开发根目录：'+state.roots.join('、'):'未设置可用开发目录，可在「项目产物」中输入项目路径。'
    summary([['Agent 工作树',state.worktreeOlder+' 未活跃'],['项目产物',state.older+' 未活跃'],['临时缓存',state.minAge+' 未活跃']],'scope')
    content.append(el('p','扫描只读取文件信息和 Git 状态。选择清理目标后，需再次确认具体目录和处理方式。'))
  }
}
function schedule(){
  window.clearTimeout(timer)
  if(visible && busy[phase]) timer=window.setTimeout(()=>request(()=>invoke('status')),900)
}
async function request(call:()=>Promise<GcState>){
  if(pending)return
  pending=true
  document.querySelector('main')!.inert=true
  try {render(await call())}
  catch(error){
    note(String(error))
    phase='error'
    footer.hidden=false
    footer.replaceChildren(button('重新读取状态',()=>request(()=>invoke('status'))))
  } finally {
    pending=false
    document.querySelector('main')!.inert=false
    schedule()
  }
}
category.onchange=()=>{root.hidden=category.value!=='artifacts'}
byId('scan').onclick=()=>{
  selected.clear();mode='trash';query='';eligibleOnly=false
  request(()=>invoke('scan',category.value,root.hidden?'':root.value.trim()))
}
window.desk?.on('visibility',v=>{visible=v;schedule()})
request(()=>invoke('status'))
