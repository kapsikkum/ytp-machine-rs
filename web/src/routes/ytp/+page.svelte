<script lang="ts">
  import { onMount } from 'svelte';
  import { goto } from '$app/navigation';

  onMount(() => {
    void goto('/', { replaceState: true });
  });
</script>

<svelte:head><title>say · YTP Machine</title></svelte:head>
