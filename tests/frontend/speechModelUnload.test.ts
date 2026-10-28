import { expect, test } from 'bun:test';
import { SpeechModelUnloadButton } from '../../src/components/SpeechModelUnloadButton';

for (const blocked of [
  {loaded:false}, {available:false}, {busy:true}, {unloading:true},
]) {
  test(`manual unload cannot be clicked with ${JSON.stringify(blocked)}`, () => {
    let called=0;
    const button=SpeechModelUnloadButton({loaded:true,available:true,busy:false,unloading:false,
      ...blocked,onUnload:()=>{called++;}});
    expect(button.props.disabled).toBe(true);
    button.props.onClick();
    expect(called).toBe(0);
  });
}
test('idle loaded speech models expose a labeled unload button', () => {
  let called=0;
  const button=SpeechModelUnloadButton({loaded:true,available:true,busy:false,unloading:false,onUnload:()=>{called++;}});
  expect(button.props.disabled).toBe(false);
  expect(button.props['aria-label']).toBe('Unload speech models');
  button.props.onClick();
  expect(called).toBe(1);
});
