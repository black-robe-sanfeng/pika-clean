import { useEffect, useState } from 'react';
import { api, type CpuGroup, type CpuResult, type CpuTask } from '../api';
import { Check } from '../components/Check';
import { Icon } from '../components/Icon';
import { Sheet } from '../components/Sheet';
import { t } from '../lib/i18n.ts';

function CpuAlert() {
  const [on, setOn] = useState<boolean>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState(false);

  useEffect(() => {
    api.settingsGet().then((s) => setOn(s.runaway_alert), () => setError(true));
  }, []);

  async function change(value: boolean) {
    setPending(true);
    setOn(value);
    try {
      await api.runawayAlertSet(value);
      setError(false);
    } catch {
      setOn(!value);
      setError(true);
    } finally {
      setPending(false);
    }
  }

  return (
    <div className="group">
      <label className="row">
        <span className="grow">
          <span>{t('CPU 持续高占用提醒')}</span>
          <small style={{ whiteSpace: 'normal' }}>{t('整机或单个进程连续 5 分钟占用至少 90% 时通知。常见编译器只计入整机。')}</small>
          {error && <small role="alert">{t('无法更新提醒设置')}</small>}
        </span>
        <input className="sw" type="checkbox" checked={on ?? false} disabled={pending || on == null} onChange={(e) => change(e.target.checked)} />
      </label>
    </div>
  );
}

function taskInfo(task: CpuTask) {
  const kind = {
    compiler: t('编译器'), package: t('构建与打包'), docker_build: t('Docker 镜像构建'), vm: t('虚拟机'), other: '',
  }[task.kind];
  return [kind, task.target, 'PID ' + task.pid, task.lowered && t('优先级已降低')].filter(Boolean).join(' · ');
}

function outcome(status?: CpuResult['status']) {
  if (status === 'lowered') return t('优先级已降低');
  if (status === 'skipped') return t('复查后已跳过');
  return t('未能降低优先级');
}

type Phase = 'scanning' | 'select' | 'review' | 'applying' | 'done' | 'error';

export function SmartCpuSheet({ onClose }: { onClose: () => void }) {
  const [phase, setPhase] = useState<Phase>('scanning');
  const [groups, setGroups] = useState<CpuGroup[]>([]);
  const [expanded, setExpanded] = useState<number[]>([]);
  const [picked, setPicked] = useState<string[]>([]);
  const [results, setResults] = useState<CpuResult[]>([]);

  async function scan() {
    setPhase('scanning');
    setGroups([]);
    setPicked([]);
    setResults([]);
    try {
      const data = await api.smartCpuScan();
      const first = data.findIndex((g) => g.tasks.some((task) => task.eligible));
      setExpanded([first < 0 ? 0 : first]);
      setGroups(data);
      setPhase('select');
    } catch {
      setPhase('error');
    }
  }

  useEffect(() => {
    const timer = setTimeout(scan, 0);
    return () => clearTimeout(timer);
  }, []);

  const selecting = phase === 'select';
  const reviewing = phase === 'review';
  const busy = phase === 'applying';
  const done = phase === 'done';
  const canChoose = (task: CpuTask) => task.eligible && !task.lowered && task.kind === 'compiler';
  const eligible = groups.flatMap((g) => g.tasks.filter(canChoose));
  const chosen = eligible.filter((task) => picked.includes(task.id));

  async function lower() {
    if (!reviewing || !chosen.length) return;
    setPhase('applying');
    try {
      setResults(await api.smartCpuLower(chosen.map((task) => task.id)));
      setPhase('done');
    } catch {
      setPhase('error');
    }
  }

  return (
    <Sheet open title={t('智能 CPU 优化')} onClose={() => !busy && onClose()} footer={
      <div style={{ display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: 8 }}>
        <span className="grow" role="status">
          {phase === 'scanning' && t('正在扫描…')}
          {busy && t('正在复查进程…')}
          {(selecting || reviewing) && eligible.length > 0 && t('已选 {0} 项', chosen.length)}
        </span>
        {reviewing && <button className="btn sm" onClick={lower}>{t('确认降低优先级')}</button>}
        {reviewing && <button className="btn sm gray" onClick={() => setPhase('select')}>{t('返回')}</button>}
        {(selecting || done || phase === 'error') && <button className="btn sm gray" onClick={scan}>{t('刷新')}</button>}
        {selecting && eligible.length > 0 && <button className="btn sm" disabled={!chosen.length} onClick={() => setPhase('review')}>{t('降低优先级')}</button>}
      </div>
    }>
      {phase === 'error' && <p role="alert">{t('无法确认进程状态，请重新扫描。')}</p>}
      {selecting && (
        <>
          <p>{t('100% 表示占满一个核心。展开查看高占用进程和构建任务。')}</p>
          {groups.some((g) => g.tasks.some((task) => task.kind === 'docker_build')) && (
            <small>{t('检测到 Docker 构建。虚拟机还运行其他任务，无法单独计算构建占用。')}</small>
          )}
          {!eligible.length && <p role="status">{t('目前没有可降低优先级的编译进程。')}</p>}
        </>
      )}
      {(reviewing || busy) && <p>{t('只调整所选编译进程，直到进程退出。任务会继续运行，编译可能变慢，CPU 占用不一定下降。')}</p>}
      {done && <p role="status">{t('调整结果 · 下方显示扫描时的 CPU 占用')}</p>}
      {(selecting || reviewing || busy || done) && groups.map((group, index) => {
        const tasks = selecting ? group.tasks : group.tasks.filter((task) => chosen.includes(task));
        if (!selecting && !tasks.length) return null;
        const open = !selecting || expanded.includes(index);
        const Header = selecting ? 'button' : 'div';
        const options = group.tasks.filter(canChoose);
        return (
          <div key={index} className="group plain">
            <Header className="row" disabled={selecting && !tasks.length} aria-expanded={selecting && tasks.length ? open : undefined}
              onClick={selecting ? () => setExpanded((ids) => open ? ids.filter((i) => i !== index) : [...ids, index]) : undefined}>
              <span className="grow">
                <strong>{group.name}</strong>
                {selecting && <small style={{ whiteSpace: 'normal' }}>{t('自身 {0}% · 子进程 {1}%', group.self_pct.toFixed(1), group.children_pct.toFixed(1))}</small>}
                {selecting && options.length > 0 && <small style={{ color: 'var(--blue)' }}>{t('可调整的编译进程 · {0}', options.length)}</small>}
              </span>
              {selecting && <strong className="num">{(group.self_pct + group.children_pct).toFixed(1)}%</strong>}
              {selecting && !!tasks.length && <span style={{ display: 'flex', rotate: open ? '90deg' : '0deg' }}><Icon name="chev" className="chev" /></span>}
            </Header>
            {open && tasks.map((task) => {
              const selectable = selecting && canChoose(task);
              const Row = selectable ? 'label' : 'div';
              return (
                <Row className="row" key={task.id}>
                  <span className="grow" style={{ overflowWrap: 'anywhere' }}>
                    <span>{task.name}</span>
                    <small style={{ whiteSpace: 'normal' }}>{taskInfo(task)}</small>
                    {done && <strong>{outcome(results.find((r) => r.id === task.id)?.status)}</strong>}
                  </span>
                  <span className="num">{task.cpu_pct.toFixed(1)}%</span>
                  {selectable && (
                    <Check all={picked.includes(task.id)} aria-label={task.name + ' · PID ' + task.pid}
                      onChange={() => setPicked((ids) => ids.includes(task.id) ? ids.filter((id) => id !== task.id) : [...ids, task.id])} />
                  )}
                </Row>
              );
            })}
          </div>
        );
      })}
      {(selecting || phase === 'scanning') && <CpuAlert />}
    </Sheet>
  );
}
