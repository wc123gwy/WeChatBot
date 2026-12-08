import {useEffect,useState} from 'react';
import {command,desktopAvailable,type Bootstrap} from '../lib/desktop';
import {componentRepairHint,nativeConnectionErrorText,readResume} from '../lib/connection-resume';
import type {NativeStatus} from '../pages/NativeConnection';

type ResumeConnectionStatus = {current_connection:Bootstrap['current_connection'];api_enabled:boolean};
type ResumeNotice = {accountId:string;message:string;kind:'connection'|'api'};
const retryMs=5000;
const retryMessages=new Map([
  ['NATIVE_CORE_UNAVAILABLE','等待微信核心模块就绪，稍后自动重试。'],
  ['NATIVE_LOGIN_REQUIRED','等待同一账号登录微信，登录后自动恢复连接。'],
  ['NATIVE_IDENTITY_UNVERIFIED','等待核验已登录的微信账号，稍后自动重试。'],
  ['NATIVE_PROCESS_UNAVAILABLE','微信进程已退出，稍后重新检测。'],
  ['NATIVE_BUSY','微信连接正在释放，稍后自动恢复。'],
]);

// Only the account and options explicitly approved by the user may be restored.
export function useConnectionResume(enabled:boolean,data:Bootstrap,nativeStatus:NativeStatus|null,refresh:()=>Promise<void>){
  const accountId=data.current_connection.account_id;
  const connected=Boolean(accountId&&nativeStatus?.connected&&nativeStatus.account_id===accountId);
  const [state,setState]=useState<ResumeNotice|null>(null);
  const [apiNotice,setApiNotice]=useState<ResumeNotice|null>(null);
  useEffect(()=>{
    if(!enabled||!desktopAvailable||!accountId||data.status.api_enabled)return;
    const approvedAccount=accountId;
    let active=true,pending=false;
    async function restoreApi(){
      const saved=readResume();
      if(pending||saved?.accountId!==approvedAccount||saved.apiPort===null)return;
      pending=true;
      try{
        const current=await command<ResumeConnectionStatus>('resume_connection_status');
        const latest=readResume();
        if(!active||latest?.accountId!==approvedAccount||latest.apiPort!==saved.apiPort||
          current.current_connection.account_id!==approvedAccount||current.current_connection.selection_required)return;
        if(!current.api_enabled){
          await command('set_api_enabled',{enabled:true,port:saved.apiPort});
        }
        await refresh();
        if(active)setApiNotice(null);
      }catch(e){if(active)setApiNotice({accountId:approvedAccount,kind:'api',message:e instanceof Error?e.message:String(e)});}
      finally{pending=false;}
    }
    void restoreApi();
    const timer=window.setInterval(()=>void restoreApi(),retryMs);
    return()=>{active=false;window.clearInterval(timer);};
  },[enabled,accountId,refresh,data.status.api_enabled]);
  useEffect(()=>{
    if(!enabled||!desktopAvailable||!accountId)return;
    let alive=true,busy=false,failedProcess:number|null=null,failedMessage='',retryAfter=0;
    const preference=()=>{
      const saved=readResume();
      return alive&&saved?.accountId===accountId?saved:null;
    };
    const clear=()=>{if(alive)setState(previous=>previous?.accountId===accountId?null:previous);};
    const show=(kind:ResumeNotice['kind'],message:string)=>{
      if(alive)setState(previous=>previous?.accountId===accountId&&previous.kind===kind&&previous.message===message?previous:{accountId,kind,message});
    };
    async function restore(){
      const saved=preference();
      if(busy)return;
      if(!saved?.connect){failedProcess=null;clear();return;}
      busy=true;
      const kind='connection';
      try{
        let status=await command<NativeStatus>('native_status');
        if(!preference())return;
        if(!status.connected&&saved.connect){
          if(!status.component_available){show(kind,componentRepairHint);return;}
          const current=await command<ResumeConnectionStatus>('resume_connection_status');
          if(current.current_connection.account_id!==accountId||current.current_connection.selection_required||!preference()?.connect)return;
          const ids=await command<number[]>('native_processes',{accountId});
          if(!preference()?.connect)return;
          if(ids.length!==1){
            failedProcess=null;
            show(kind,ids.length?'发现多个微信进程，请到连接页选择。':'等待同一账号登录微信，登录后自动恢复连接。');
            return;
          }
          if(ids[0]===failedProcess&&Date.now()<retryAfter){show(kind,failedMessage);return;}
          try{
            status=await command<NativeStatus>('native_connect',{accountId,revision:current.current_connection.revision,processId:ids[0]});
            if(!status.connected)throw Object.assign(new Error(status.error_code??'微信连接尚未恢复。'),{code:status.error_code});
            await refresh();
          }catch(error){
            const code=(error as {code?:string}|null)?.code;
            const retryMessage=retryMessages.get(code??'');
            if(retryMessage){
              failedProcess=ids[0];retryAfter=Date.now()+30000;
              failedMessage=retryMessage;
              show(kind,failedMessage);
            }else if(!['BUSY','NATIVE_ALREADY_CONNECTED','CONNECTION_CHANGED'].includes(code??'')){
              retryAfter=Infinity;
              failedProcess=ids[0];
              failedMessage=code==='NATIVE_COMPONENT_INVALID'?nativeConnectionErrorText(error):`自动连接未成功：${nativeConnectionErrorText(error)}。可在连接页重试。`;
              show(kind,failedMessage);
            }
            return;
          }
        }
        failedProcess=null;
        clear();
      }catch(e){show(kind,e instanceof Error?e.message:String(e));}
      finally{busy=false;}
    }
    void restore();
    const timer=window.setInterval(()=>void restore(),retryMs);
    return()=>{alive=false;window.clearInterval(timer);};
  },[enabled,accountId,refresh]);
  if(!enabled)return '';
  if(apiNotice?.accountId===accountId&&!data.status.api_enabled)return apiNotice.message;
  return state?.accountId===accountId&&!connected?state.message:'';
}

export function useNativeConnectionStatus(accountId:string|null,enabled:boolean){
  const [status,setStatus]=useState<NativeStatus|null>(null);
  useEffect(()=>{
    setStatus(null);if(!enabled||!desktopAvailable||!accountId)return;
    let alive=true,pending=false;
    const read=async()=>{if(pending)return;pending=true;try{const next=await command<NativeStatus>('native_status');if(alive)setStatus(next);}catch{if(alive)setStatus(null);}finally{pending=false;}};
    void read();const timer=setInterval(()=>void read(),2000);return()=>{alive=false;clearInterval(timer);};
  },[accountId,enabled]);
  return status;
}
