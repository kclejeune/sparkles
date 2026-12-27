<script lang="ts">
  import type { Task } from '$lib/api';
  import { principalKey } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import { isActive } from '$lib/backups';
  import TaskProgress from './TaskProgress.svelte';

  let { onfinish }: { onfinish?: (task: Task) => void } = $props();
  /** `by` is the caller who started the task. No other caller is shown it. */
  type Job = { title: string; task: Task; by: string | null };
  let jobs = $state<Job[]>([]);
  const own = $derived(jobs.filter((j) => j.by === principalKey(auth.who)));

  /** Keep each dismissed operation in the owning view even if a new dialog opens. */
  export function follow(title: string, task: Task) {
    if (!jobs.some((j) => j.task.id === task.id))
      jobs.unshift({ title, task, by: principalKey(auth.who) });
  }
</script>

{#each own as job (job.task.id)}
  <section class="panel" aria-label={job.title}>
    <div class="panel-head">
      <strong>{job.title}</strong>
      {#if !isActive(job.task)}
        <button class="btn sm" onclick={() => (jobs = jobs.filter((j) => j !== job))}
          >Dismiss outcome</button
        >
      {/if}
    </div>
    <TaskProgress
      task={job.task}
      onfinish={(t) => {
        // The original dialog already reported tasks dismissed after completion.
        if (!isActive(job.task)) return;
        job.task = t;
        onfinish?.(t);
      }}
    />
    {#if job.task.detail != null}
      <details>
        <summary>Task report</summary>
        <pre>{JSON.stringify(job.task.detail, null, 2)}</pre>
      </details>
    {/if}
  </section>
{/each}

<style>
  pre {
    overflow: auto;
    max-height: 16rem;
  }
</style>
