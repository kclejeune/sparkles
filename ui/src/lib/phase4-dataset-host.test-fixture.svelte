<script lang="ts">
  import { provideDatasetCreateRecovery } from './dataset-create.svelte';
  import { provideUploadDrafts } from './upload-drafts.svelte';
  import DatasetPage from '../routes/datasets/[name]/+page.svelte';

  provideUploadDrafts();
  provideDatasetCreateRecovery();
</script>

<DatasetPage />
