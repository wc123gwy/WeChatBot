import {expect,it,vi} from 'vitest';
import {useWorkbench} from './useWorkbench';

const mock=vi.hoisted(()=>({command:vi.fn(),state:vi.fn()}));
vi.mock('react',()=>({
  useState:(initial:unknown)=>[initial,mock.state],
  useRef:(initial:unknown)=>({current:initial}),
  useCallback:(fn:()=>unknown)=>fn,
  useEffect:()=>{},
}));
vi.mock('../lib/desktop',()=>({desktopAvailable:true,command:mock.command}));

it('does not overwrite a newer workbench snapshot with a late refresh',async()=>{
  let finishOld!: (value: unknown)=>void;
  mock.command.mockReturnValueOnce(new Promise(done=>{finishOld=done;}))
    .mockResolvedValueOnce({status:{api_enabled:false}});
  const workbench=useWorkbench();
  const old=workbench.refresh();
  await workbench.refresh();
  finishOld({status:{api_enabled:true}});
  await old;
  expect(mock.state.mock.calls).toEqual([[{status:{api_enabled:false}}],[true]]);
});
