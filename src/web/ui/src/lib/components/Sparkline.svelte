<script lang="ts">
  let { trend }: { trend?: number[] } = $props();
  const bars = $derived.by(() => {
    if (!trend) return [];
    const max = Math.max(...trend, 1);
    return trend.map(v => v / max * 0.85 + 0.15);
  });
</script>

<div class="flex h-[18px] w-[72px] items-end gap-[2px]" aria-hidden="true">
  {#each bars as b}
    <div
      class="w-[3px] shrink-0 rounded-[1px] bg-ink-muted dark:bg-ink-mutedDark"
      style:height="{b * 18}px"
      style:opacity={0.35 + b * 0.45}
    ></div>
  {/each}
</div>
