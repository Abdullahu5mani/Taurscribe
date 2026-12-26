import { SpeechBenchmark } from '../models/SpeechBenchmark';
import { Head } from './chrome';

export function StepBenchmark({ models, pending, onUseDictation, onNext }: {
  models: { id: string; name: string }[];
  pending: { id: string; name: string; state: { pct: number; label: string } }[];
  onUseDictation: (id: string) => void;
  onNext: () => void;
}) {
  return (
    <>
      <Head title="Test the models on this computer"
        sub="A short test finds the best one for each job here." />
      <SpeechBenchmark idPrefix="wizard" wizard models={models} pending={pending}
        onUseDictation={onUseDictation} onDone={onNext} onSkip={onNext} />
    </>
  );
}
