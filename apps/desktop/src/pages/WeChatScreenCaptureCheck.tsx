import {useEffect,useState} from 'react';
import {command,desktopAvailable} from '../lib/desktop';

type CaptureState = 'not_restricted'|'monitor_only'|'excluded'|'unknown'|'read_failed';
interface WeChatWindow {state:CaptureState;minimized:boolean}
interface RepairResult {protected_processes:number;repaired_windows:number;windows:WeChatWindow[]}

const labels:Record<CaptureState,string> = {
  not_restricted:'未设置 Windows 捕获限制',
  monitor_only:'只允许在本机显示器显示内容',
  excluded:'已被排除在屏幕捕获之外',
  unknown:'无法识别的捕获状态',
  read_failed:'Windows 未返回捕获状态',
};

export function WeChatScreenCaptureCheck(){
  const [windows,setWindows]=useState<WeChatWindow[]|null>(null);
  const [busy,setBusy]=useState(false);
  const [repairing,setRepairing]=useState(false);
  const [error,setError]=useState('');
  const [notice,setNotice]=useState('');

  async function check(){
    setBusy(true);
    setWindows(null);
    setError('');
    setNotice('');
    try{setWindows(await command<WeChatWindow[]>('check_wechat_screen_capture'));}
    catch(e){setError(String(e));}
    finally{setBusy(false);}
  }

  async function repair(){
    setRepairing(true);
    setError('');
    setNotice('');
    try{
      const result=await command<RepairResult>('repair_wechat_screen_capture');
      setWindows(result.windows);
      setNotice(result.protected_processes?'已启用持续保护，后续登录或窗口重建也会保持可捕获。':'未找到可保护的微信窗口。');
    }catch(e){setError(String(e));}
    finally{setRepairing(false);}
  }

  useEffect(()=>{if(desktopAvailable) void check();},[]);

  const restricted=Boolean(windows?.some(w=>w.state==='excluded'||w.state==='monitor_only'));
  const allUnrestricted=Boolean(windows?.length&&windows.every(w=>w.state==='not_restricted'));
  return <section className="panel" aria-labelledby="wechat-remote-screen-heading">
    <div className="section-title"><h2 id="wechat-remote-screen-heading">微信远程画面</h2></div>
    <div className="actions">
      <button className="button" disabled={!desktopAvailable||busy||repairing} onClick={()=>void check()}>
        {busy?'正在检测…':'重新检测'}
      </button>
      {windows&&<button className="button primary" disabled={!desktopAvailable||busy||repairing} onClick={()=>void repair()}>
        {repairing?'正在修复…':'修复并保持可捕获'}
      </button>}
    </div>
    {error&&<p className="error-notice" role="alert">{error}</p>}
    {notice&&<p role="status">{notice}</p>}
    {windows&&<div role="status">
      {windows.length===0?<p>当前桌面未检测到可见的微信窗口。请打开微信后重试。</p>:<ul>
        {windows.map((w,i)=><li key={i}>窗口 {i+1}：{labels[w.state]}{w.minimized?' · 已最小化':''}</li>)}
      </ul>}
      {allUnrestricted?<p>Windows 已允许捕获微信窗口。请在 GameViewer 中确认画面。</p>:null}
    </div>}
    <details>
      <summary>处理方法</summary>
      <p>登录后再检测。主窗口不可见时，可在微信获得焦点后按 Ctrl+, 打开设置。在「通用 → 功能」关闭「演示屏幕时隐藏微信主窗口」，然后重新检测。</p>
      <p>WeRC 连接当前微信后会自动启用持续保护。微信重启并重新连接后也会重新挂载；如果自动处理失败，可点击“修复并保持可捕获”重试。</p>
    </details>
  </section>;
}
