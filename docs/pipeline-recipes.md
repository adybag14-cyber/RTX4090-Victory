# Preparing pipelines on a first launch

VIctory records the guest pipelines the title requests in `pipelines/early-pipelines.txt` under its cache directory. A recipe carries those 128-bit keys to another cache. When the title creates a matching pipeline, the renderer queues its own shader and graphics state for background compilation. Different blend, depth and input states can produce different keys for the same pair of shaders.

Older builds could lose the most recent keys on an interrupted run. In one captured storefront transition, all eleven states with long waits were absent from the final early list. A native wait log from the same run can recover those keys. Supply both `--early-list` and `--wait-log` to export their deduplicated union. A separately saved native pipeline library can still provide driver-compiled pipelines.

The current recorder appends new keys on a background thread with a 100 ms batching interval. Normal exit and suspend also flush pending keys. In Windows subprocess tests, another process could read the keys after about 104–105 ms while the recorder was still running. The key list is a compilation hint. A driver still has to produce each native pipeline before its first draw.

Export a recipe from a **completed run**. Keep a JSON record of the effective console and rendering settings for that run. The built-in launcher can print its settings before launch. For an external launcher, use its resolved settings and record any scene or checkpoint identity needed for the comparison.

```powershell
$guest = 'D:\Games\MyDump\game_scarlett_master.exe'
.\target\release\victory.exe play --rtx4090 --native-fps 60 --print-settings |
    Set-Content -Encoding utf8 profile.json

python scripts/pipeline_recipe.py export --title $guest --profile profile.json `
    --early-list 'D:\VictoryCache\pipelines\early-pipelines.txt' --recipe cell-recipe.json
```

Repeat `--early-list` to combine completed runs made with the same title and effective settings. A raw early list carries no provenance, so the exporting user supplies that association. The exported file contains a format version, SHA-256 digests of the title executable, normalized profile JSON and key list, and the sorted unique keys.

For a smaller recipe, enable native present timing and pipeline info logging while playing a route. Use the resulting renderer log to select the exact pipeline states whose waits exceeded the frame budget. For example, the following selects waits of at least 100 ms. Repeat `--wait-log` for additional routes with the same settings. The recipe contains no shader bytecode.

```powershell
python scripts/pipeline_recipe.py export --title $guest --profile profile.json `
    --wait-log run.log --min-wait-ms 100 --recipe scene-stalls.json
```

Apply the recipe before launching the same title and profile. Supply the destination's independently resolved effective profile. For `play --print-settings` output, the fingerprint excludes the cache directory, data directory, log filter and native-present timing switch. It includes the console, rendering settings, SDK location and other metadata. JSON object ordering and whitespace may differ. Use a new cache directory with an absent or empty `pipelines` subdirectory. The script publishes the list as one file using a hard link, which NTFS supports.

```powershell
$env:VICTORY_CACHE_DIR = 'D:\VictoryCache\cell-recipe-trial'
.\target\release\victory.exe play --rtx4090 --native-fps 60 --print-settings |
    Set-Content -Encoding utf8 trial-profile.json
python scripts/pipeline_recipe.py apply --title $guest --profile trial-profile.json `
    --recipe cell-recipe.json --cache $env:VICTORY_CACHE_DIR
if ($LASTEXITCODE -eq 0) {
    .\target\release\victory.exe play $guest --rtx4090 --native-fps 60
}
```

Check the run log for `title pipelines to start early` and the expected key count. The renderer can compile only keys the current title actually creates. Compilation still uses the normal worker and frame budgets, so readiness at first use and visible geometry require measurement on the target machine.
