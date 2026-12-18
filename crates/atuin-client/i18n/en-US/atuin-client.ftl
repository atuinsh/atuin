hub-linked = Successfully linked CLI account to Hub
theme-color-invalid = tried to load string as a color unsuccessfully: ({ $name }={ $color }) { $error }
theme-load-failed = could not load theme { $name }: { $error }
logout-done = You have logged out!
logout-not-logged-in = You are not logged in
plugin-update-rollback-failed = failed to roll back the update, you may need to reinstall Atuin: { $error }
sync-version-mismatch = version mismatch: to sync, the server needs to run a newer version of Atuin (client: { $client }, server: { $server })
lua-config-orgs-deprecated = { $path } sets `orgs`, which is deprecated, as a project belongs to one organization. Atuin reads it as `{ $org }`, so write that instead.
settings-path-empty = { $key } is empty, so Atuin uses its default
settings-path-unexpanded = { $key }: failed to expand { $raw } ({ $error }), so Atuin uses it as written; write $$ for a literal $
sync-upload-start = Uploading { $count } records to { $host }/{ $tag }
sync-download-start = Downloading { $count } records from { $host }/{ $tag }
store-pull-force = Forcing local overwrite!
store-pull-clear = Clearing local store
store-push-force = Forcing remote store overwrite!
store-push-clear = Clearing remote store
sync-packfile-unexpandable = skipping unexpandable packfile manifest { $manifest } (host { $host }, idx { $idx }): { $error }. you have lost data.
sync-records-skipped-wrong-key = { $count ->
    [one] 1 record is encrypted with a key that this machine doesn't have
   *[other] { $count } records are encrypted with a key that this machine doesn't have
}
import-bash-time-reversal = time reversal detected in Bash history; commands may be ordered incorrectly
