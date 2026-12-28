import { Fragment, useEffect, useState } from 'react';
import { api, type SmartMemoryResult, type SmartMemoryRow } from '../api';
import { Check } from '../components/Check';
import { Sheet } from '../components/Sheet';
import { mem } from '../lib/fmt';
import { t } from '../lib/i18n.ts';

function details(row: SmartMemoryRow) {
  const kind = {
    host: t('应用及 WebKit 子进程'), mcp: 'MCP', webkit: 'WebKit', ai: t('AI 工具'), dev: t('开发服务'), protected: t('受保护'), orphan: t('后台进程'),
  }[row.kind];
  const age = row.age_seconds >= 3600
    ? t('已运行 {0} 小时', Math.floor(row.age_seconds / 3600))
    : t('已运行 {0} 分钟', Math.floor(row.age_seconds / 60));
  return [kind, row.owner, `PID ${row.pid}`, age, row.ports.length ? t('端口 {0}', row.ports.join(', ')) : null].filter(Boolean).join(' · ');
}

function reason(row: SmartMemoryRow) {
  const reasons = {
    host: t('将退出整个应用，请先保存工作。'),
    protected: t('受保护的应用或工具'),
    active: t('检测到 CPU 活动或网络连接'),
    unknown: t('采样信息不足，无法判断是否闲置'),
    managed: t('仍有关联的应用或父进程'),
    disabled: t('标准输入已断开，且 Codex 已禁用同名服务'),
    duplicate: t('发现多个同类实例，可能属于不同会话'),
    orphan: t('可能是原任务退出后留下的进程'),
    old: t('运行时间较长，请确认任务是否结束'),
    listening: t('正在监听端口，可能仍有项目依赖它'),
    recent: t('刚启动不久'),
  };
  const hints = [reasons[row.reason]];
  if (row.disabled && row.reason !== 'disabled') hints.push(t('Codex 配置已禁用同名服务'));
  if (row.duplicate && row.reason !== 'duplicate') hints.push(reasons.duplicate);
  if (row.kind === 'ai' && row.risk === 'keep' && row.age_seconds >= 6 * 3600) hints.push(t('会话工具已运行至少 6 小时'));
  return hints.join('\n');
}

function outcome(status?: SmartMemoryResult['status']) {
  if (!status) return t('未收到退出结果');
  return {
    exited: t('已退出'),
    skipped: t('复查后已跳过'),
    running: t('仍在运行'),
    failed: t('请求退出失败'),
  }[status];
}

type Phase = 'scanning' | 'select' | 'review' | 'quitting' | 'done' | 'error';

export function SmartMemorySheet({ onClose }: { onClose: () => void }) {
  const [phase, setPhase] = useState<Phase>('scanning');
  const [rows, setRows] = useState<SmartMemoryRow[]>([]);
  const [picked, setPicked] = useState<string[]>([]);
  const [results, setResults] = useState<SmartMemoryResult[]>([]);

  async function scan() {
    setPhase('scanning');
    setRows([]);
    setPicked([]);
    setResults([]);
    try {
      setRows(await api.smartMemoryScan());
      setPhase('select');
    } catch {
      setPhase('error');
    }
  }

  useEffect(() => {
    // 开发模式会重复挂载，避免生成两个互相覆盖的扫描报告。
    const timer = setTimeout(scan, 0);
    return () => clearTimeout(timer);
  }, []);

  const chosen = rows.filter((row) => row.risk !== 'keep' && picked.includes(row.id));
  async function quit() {
    if (phase !== 'review' || !chosen.length) return;
    setPhase('quitting');
    try {
      setResults(await api.smartMemoryQuit(chosen.map((row) => row.id)));
      setPhase('done');
    } catch {
      setPhase('error');
    }
  }

  const selecting = phase === 'select';
  const selectableCount = rows.filter((row) => row.risk !== 'keep').length;
  const reviewing = phase === 'review';
  const done = phase === 'done';
  const groups = { suggest: t('建议清理'), confirm: t('需要确认'), keep: t('建议保留') };
  const summary = t('已选 {0} 项，当前占用 {1}', chosen.length, mem(chosen.reduce((sum, row) => sum + row.mem_bytes, 0)));
  return (
    <Sheet
      key={reviewing || phase === 'quitting' ? 'review' : 'scan'}
      open
      title={t('智能内存清理')}
      onClose={() => phase !== 'quitting' && onClose()}
      footer={
        <div style={{ display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: 10 }}>
          {/* 确认按钮和上一步的「继续」错开，避免双击直接退出。 */}
          {reviewing && <button className="btn sm" onClick={quit}>{t('确认退出')}</button>}
          <span className="grow" role="status">
            {phase === 'scanning' && t('正在扫描…')}
            {phase === 'quitting' && t('正在复查并请求退出…')}
            {((selecting && selectableCount > 0) || reviewing) && summary}
          </span>
          {reviewing && <button className="btn gray sm" onClick={() => setPhase('select')}>{t('返回')}</button>}
          {(selecting || done || phase === 'error') && <button className="btn gray sm" onClick={scan}>{t('重新扫描')}</button>}
          {selecting && selectableCount > 0 && <button className="btn sm" disabled={!chosen.length} onClick={() => setPhase('review')}>{t('继续')}</button>}
        </div>
      }
    >
      {phase === 'error' && <p role="alert">{t('无法确认进程状态，请重新扫描。')}</p>}
      {((selecting && selectableCount > 0) || phase === 'scanning') && <p>{t('在本机检查后台工具、WebKit 和开发服务。只勾选确定不用的进程。')}</p>}
      {selecting && rows.length > 0 && !selectableCount && (
        <p role="status">{t('本次检查了 {0} 项，建议全部保留。如需释放内存，请先保存工作，再从所属应用退出或停止任务。', rows.length)}</p>
      )}
      {selecting && !rows.length && <p>{t('没有找到相关进程。')}</p>}
      {(reviewing || phase === 'quitting') && <p>{t('退出以下进程可能中断任务或丢失未保存的工作。请确认相关项目和会话已不再使用。')}</p>}
      {done && <p role="status">{t('退出结果 · 下方显示扫描时的内存占用')}</p>}
      {Object.entries(groups).map(([risk, title]) => {
        const group = (selecting ? rows : chosen).filter((row) => row.risk === risk);
        if (!group.length || phase === 'error') return null;
        return (
          <Fragment key={risk}>
            {!done && <div className="gh">{title} · {group.length}</div>}
            <div className="group plain">
              {group.map((row) => {
                const selectable = selecting && risk !== 'keep';
                const Row = selectable ? 'label' : 'div';
                return (
                  <Row key={row.id} className="row">
                    <span className="grow" style={{ overflowWrap: 'anywhere' }}>
                      <strong style={{ whiteSpace: 'normal' }}>{row.name}</strong>
                      <small style={{ whiteSpace: 'normal' }}>{details(row)}</small>
                      <span style={{ whiteSpace: 'pre-line' }}>{done ? outcome(results.find((r) => r.id === row.id)?.status) : reason(row)}</span>
                    </span>
                    <span className="num">{mem(row.mem_bytes)}</span>
                    {selectable && (
                      <Check
                        all={picked.includes(row.id)}
                        aria-label={`${row.name} · PID ${row.pid}`}
                        onChange={() => setPicked((ids) => ids.includes(row.id) ? ids.filter((id) => id !== row.id) : [...ids, row.id])}
                      />
                    )}
                  </Row>
                );
              })}
            </div>
          </Fragment>
        );
      })}
    </Sheet>
  );
}
