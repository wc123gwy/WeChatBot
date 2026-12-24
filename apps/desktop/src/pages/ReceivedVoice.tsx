import {useEffect,useRef,useState} from 'react';
import {command,type FileAsset} from '../lib/desktop';
import {Transcription} from './Transcription';

function message(e:unknown) {return e instanceof Error?e.message:String(e);}

export function ReceivedVoice({accountId,position,connected}:{accountId:string;position:number;connected:boolean}) {
  const [saved,setSaved]=useState<boolean|null>(null),[busy,setBusy]=useState(false);
  const [reading,setReading]=useState(false),[error,setError]=useState(''),[url,setUrl]=useState('');
  const generation=useRef(0),request=useRef<string|null>(null);
  const objectUrl=useRef(''),audio=useRef<HTMLAudioElement>(null);
  useEffect(()=>{
    const token=++generation.current;
    setSaved(null);setBusy(false);setReading(false);setError('');setUrl('');
    void command<FileAsset|null>('native_received_voice_asset',{accountId,position}).then(
      asset=>{if(token===generation.current)setSaved(Boolean(asset));},
      e=>{if(token===generation.current){setSaved(false);setError(message(e));}}
    );
    return()=>{
      generation.current++;
      const id=request.current;request.current=null;
      if(id)void command('cancel_browse',{requestId:id}).catch(()=>{});
      if(objectUrl.current)URL.revokeObjectURL(objectUrl.current);
      objectUrl.current='';
    };
  },[accountId,position]);
  // The background worker caches new voices; show the result without a click.
  useEffect(()=>{
    if(saved!==false||!connected||busy)return;
    let active=true,checks=0,timer:ReturnType<typeof setTimeout>;
    const check=()=>{
      timer=setTimeout(()=>{
        void command<FileAsset|null>('native_received_voice_asset',{accountId,position}).then(asset=>{
          if(!active)return;
          if(asset){setError('');setSaved(true);}
          else if(++checks<60)check();
        },()=>{});
      },checks<20?2000:15000);
    };
    check();
    return()=>{active=false;clearTimeout(timer);};
  },[accountId,position,connected,saved,busy]);

  async function prepare() {
    if(busy||saved===null)return;
    const token=generation.current;
    setBusy(true);setError('');
    try {
      // Recheck the cache even if audio arrived after the bubble was drawn.
      const cached=await command<FileAsset|null>('native_received_voice_asset',{accountId,position});
      if(token!==generation.current)return;
      if(!cached) {
        setSaved(false);
        if(!connected)return;
        const requestId=crypto.randomUUID();
        request.current=requestId;setReading(true);
        await command<FileAsset>('native_received_voice_read',{accountId,position,requestId});
        if(token!==generation.current)return;
        request.current=null;setReading(false);
      }
      setSaved(true);
      const values=await command<number[]>('native_received_voice_preview',{accountId,position});
      const bytes=new Uint8Array(values);values.fill(0);
      try {
        if(token!==generation.current)return;
        if(bytes.length<44||bytes.length>1920044)throw new Error('语音内容大小无效');
        const next=URL.createObjectURL(new Blob([bytes],{type:'audio/wav'}));
        if(objectUrl.current)URL.revokeObjectURL(objectUrl.current);
        objectUrl.current=next;setUrl(next);
      }finally{bytes.fill(0);}
    }catch(e){
      if(token===generation.current) {
        const code=(e as {code?:string})?.code;
        if(code==='RECEIVED_MEDIA_NOT_FOUND')setSaved(false);
        if(code!=='QUERY_CANCELED')setError(message(e));
      }
    }finally{
      if(token===generation.current){request.current=null;setReading(false);setBusy(false);}
    }
  }
  function cancel(){
    const id=request.current;
    if(id)void command('cancel_browse',{requestId:id}).catch(e=>{if(request.current===id)setError(message(e));});
  }
  function close(){
    audio.current?.pause();
    if(objectUrl.current)URL.revokeObjectURL(objectUrl.current);
    objectUrl.current='';setUrl('');
  }
  const label=saved===null?'正在检查缓存…':busy?'正在读取语音…':saved?'准备预听':!connected?'刷新缓存':error?'重试读取语音':'读取语音';
  return <div className="received-voice">
    {url?<><audio ref={audio} controls preload="metadata" src={url} aria-label="收到的语音" style={{display:'block',maxWidth:'100%'}}/><button className="button" onClick={close}>收起语音</button></>
      :<button className="button" disabled={busy||saved===null} onClick={()=>void prepare()}>{label}</button>}
    {reading&&<button className="button" onClick={cancel}>取消读取</button>}
    {saved===false&&!busy&&!error&&<span className="field">{connected?'正在自动缓存语音，完成后可播放和转写。也可以点击立即读取。':'请在“当前微信”连接原账号后读取语音。'}</span>}
    {saved&&<span className="field">本机加密缓存 24 小时 · 可直接转写</span>}
    {saved&&<Transcription accountId={accountId} source={{kind:'received',position}} disabled={busy}/>}
    {error&&<p className="error-notice" role="alert">{error}</p>}
  </div>;
}
