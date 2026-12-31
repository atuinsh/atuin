unrecognized-subcommand =
    unrecognized subcommand '{ $subcommand }' and no executable named '{ $bin }' found in your PATH
desktop-capture-not-built = this atuin was built without desktop capture
cmd-contributors = List the people who have contributed to Atuin
arg-gen-completions-shell = Set the shell for generating completions
arg-gen-completions-out-dir = Set the output directory
output-search-disabled = output capture is disabled. run `atuin setup --only --output-capture --daemon` to enable
output-search-empty-query = blank query provided. please run 'atuin output search --help'
hook-malformed-json = hook payload is not valid JSON at line { $line }, column { $column }
output-search-connect-failed = could not connect to the daemon
output-search-daemon-failed = the daemon failed to search command output
output-search-load-history-failed = could not load history from the local database
output-search-write-failed = could not write search results
log-otel-collector-failed = failed to build the otel collector: { $error }
log-subscriber-init-failed = failed to initialize subscriber: { $error }
log-file-name-not-utf8 = log file name must be utf-8
otel-not-compiled = this build of atuin has no OpenTelemetry support: rebuild with the `profiling-traced` feature (e.g. `cargo build-traced`) to export `ATUIN_OTEL` traces
otel-url-not-utf8 = the given ATUIN_OTEL URL does not appear to be a utf-8 string
otel-url-invalid = the given ATUIN_OTEL failed to parse as URL: { $error }
otel-url-not-http = the given ATUIN_OTEL URL does not appear to be an HTTP(s) URL
otel-exporter-build-failed = failed to construct the exporter: { $error }
account-run-logout = Run 'atuin logout' to log out.
account-not-migrated-note = Note: Your account has not been fully migrated to Atuin Hub.
account-not-logged-in = You are not logged in
account-provide-password = please provide a password
account-passwords-differ = the passwords do not match
prompt-username = Please enter username
prompt-email = Please enter email
prompt-password = Please enter password
prompt-repeat-password = Please repeat the password
prompt-current-password = Please enter the current password
prompt-new-password = Please enter the new password
prompt-repeat-new-password = Please repeat the new password
prompt-two-factor-code = Please enter two-factor code
prompt-key-or-existing = Please enter encryption key [blank to use existing key file]
prompt-key-or-generate = Please enter encryption key [blank to generate a new key]
prompt-key-or-logout = Please enter encryption key [blank to log out and cancel]
prompt-reset-confirm = Type `delete { $username }` to delete all of your synced data and start over [blank to log out and cancel]
account-hub-authenticated = You are already authenticated with Atuin Hub.
login-legacy-logged-in = You are logged in to your sync server.
login-upgrading-legacy = You have a legacy sync session. Continuing login to upgrade to full Hub authentication.
account-not-migrated-hint = Sync will continue to work, but you can visit hub.atuin.sh to create a Hub account and link it to your existing CLI account.
login-key-generate-failed = could not load or generate encryption key
login-success = Successfully authenticated.
login-legacy-unexpected-2fa = unexpected two-factor requirement from legacy server
login-legacy-success = Logged in!
account-hub-open-url = Open this URL to authenticate with Atuin Hub:
account-hub-browser-opened = Opened your browser to authenticate with Atuin Hub. If it didn't open, visit:
account-hub-waiting = Waiting for you to authorize in your browser… (Ctrl-C to cancel)
account-hub-check-code = Check the page shows the code { $code }.
login-key-important = IMPORTANT
login-key-same-everywhere = If you are already logged in on another machine, you must ensure that the key you use here is the same as the key you used there.
login-key-find = You can find your key by running 'atuin key' on the other machine.
login-key-secret = Do not share this key with anyone.
login-key-read-more = Read more here: { $url }
login-token-needs-hub = `--token` and `ATUIN_API_TOKEN` only work with Atuin Hub, but `sync_address` is { $address }. Log in with a username and password instead.
login-token-stdin-failed = failed to read the API token from stdin
login-no-key-provided = No encryption key provided
login-key-generated = No existing key file was found, so a new key has been generated for this machine.
login-key-generated-unreadable-local = No existing key file was found, and this machine contains existing encrypted records, so you have been logged out. To start over with a new key, run `atuin store purge`, then `atuin login` again.
login-key-file-invalid = The key in existing key file at '{ $path }' is invalid
login-key-try-again = { $error }. Please try again.
login-reencrypting = Re-encrypting local store with new key
login-writing-key = Writing new key
login-starting-daemon = Starting the daemon with the new key
login-daemon-start-failed = Restart the Atuin daemon so it uses the new key: { $error }
login-key-load-failed = could not load encryption key for verification
login-key-mismatch = The encryption key on this machine does not match the data on the server.
login-key-find-correct = You can find the correct key by running 'atuin key' on a machine that already syncs successfully.
login-wrong-key-body =
    The encryption key on this machine does not match the data on the server. You have been logged out.

    To fix this, find your existing key by running `atuin key` on a machine that already syncs successfully, then run `atuin login` again here with that key.

    If you've completely lost your key, run `atuin login --reset-store` to delete all of your account's data and start over with this machine's key.
login-reset-summary = The server holds { $records ->
        [one] 1 record
       *[other] { $records } records
    } from { $machines ->
        [one] 1 machine
       *[other] { $machines } machines
    }, and at least one of them was encrypted with a different key than this machine's.
login-reset-offer = If you've completely lost your key, you can delete all of your account's synced data and start over with this machine's key. This operation cannot be undone.
login-reset-needs-terminal = This command must be run from a terminal because it requires you to type a confirmation message.
login-reset-declined =
    Your account has been left as is. Nothing was deleted, and you are now logged out.

    To set up sync on this machine, find your existing key by running `atuin key` on a machine that already syncs successfully, then run `atuin login` again here with that key.
login-reset-cannot-upload = Refusing to delete your synced data because this machine doesn't upload. Set `sync.mode` to `full` or `upload` and try again.
login-reset-unreadable-local = Refusing to delete your synced data because this machine contains local undecryptable records. Run `atuin daemon restart` to ensure it's using this machine's key, then run `atuin store purge` to delete those records, and try again.
login-reset-deleting = Deleting your synced data
login-reset-uploading = Uploading this machine's data with your new key
login-reset-overwritten = Another machine uploaded data with your old key after your synced data was deleted. This machine's key can't read it, so you have been logged out. Run `atuin logout` on every machine still syncing with your old key, then run `atuin login --reset-store` here again.
login-reset-upload-failed = Couldn't upload this machine's data yet: { $error }. The next sync will try again.
login-reset-done = This machine's key is now your account's key. Run `atuin key` and store the key somewhere safe, like a password manager.
login-reset-other-machines = Machines that are logged in with your old key will fail to sync. On those machines, run `atuin logout` followed by `atuin login` with your new key.
register-legacy-already = You are already logged in.
register-has-legacy-session = You already have a sync session. Run 'atuin login' to upgrade to full Hub authentication.
register-logout-first = Run 'atuin logout' first if you want to register a new account.
register-headless-incomplete = Username, password, and email are all required for headless registration. Continuing with interactive registration.
register-unexpected-2fa = unexpected two-factor requirement during registration
register-success-key = Registration successful! Please make a note of your key (run 'atuin key') and keep it safe.
register-key-warning = You will need it to log in on other devices, and we cannot help recover it if you lose it.
register-legacy-start = Registering for an Atuin Sync account
link-no-cli-session = No CLI session found. Please log in first with 'atuin login'.
link-both-sessions = Found both Hub and CLI sessions. Linking accounts...
link-hub-login-first = Found CLI session but no Hub session. Logging in to Hub first...
link-hub-complete = Hub authentication complete.
link-hub-authenticated = Already authenticated with Atuin Hub. Nothing to link.
link-success = Successfully linked CLI account to Hub.
delete-provide-password = please provide your password
delete-success = Your account is deleted
change-password-provide-current = please provide the current password
change-password-provide-new = please provide a new password
change-password-success = Account password successfully changed!
sync-key-load-failed = could not load encryption key
sync-key-invalid = invalid key
sync-up-down = { $uploaded }/{ $downloaded } up/down to record store
sync-history-mismatch = { $index } in history index, but { $store } in history store
sync-store-init = Running automatic history store init...
sync-rerun = Re-running sync due to new records locally
sync-complete = Sync complete! { $count } items in history database, force: { $force }
sync-status-not-logged-in = You are not logged in to a sync server - cannot show sync status
sync-status-version = Atuin v{ $version } - Build rev { $sha }
sync-status-local = [Local]
sync-status-mode = Sync mode: { $mode }
sync-status-frequency = Sync frequency: { $frequency }
sync-status-last-sync = Last sync: { $time }
sync-status-remote = [Remote]
sync-status-address = Address: { $address }
sync-status-username = Username: { $username }
store-purge-start = Purging local records that cannot be decrypted
store-purge-done = Local store purge completed OK
store-purge-failed = failed to purge local store: { $error }
cli-category-ai = AI:
cli-category-sync = Sync & account:
cli-category-sync-description = *Keep your history in sync across machines*
cli-category-data = Data:
cli-category-data-description = *Synced data beyond your shell history*
cli-category-setup = Setup:
cli-category-setup-description = *Install, configure, and troubleshoot Atuin*
cli-category-advanced = Advanced:
cmd-search = Interactive history search
cmd-stats = Calculate statistics for your history
cmd-account = Manage your sync account
cmd-setup = Setup Atuin features
cmd-init = Print Atuin's shell init script
cmd-doctor = Run the doctor to check for common issues
cmd-update = Update atuin to the latest version on your release channel
cmd-hook = Record the commands an AI agent runs, from its hooks
cmd-mcp = Start an MCP server exposing history search to AI tools (stdio)
cmd-wrapped = Watch a fun, year-in-review film of your commands and agent threads, or pipe it for a text card
arg-wrapped-year = Year to recap (defaults to last year, or this year in December)
arg-wrapped-mode = Which version of the film to play
cmd-trick-or-treat = Dig a forgotten command, or a ghost, out of your history
cmd-default-config = Print the default atuin configuration (config.toml)
cmd-info = Information about Atuin data locations and ENV vars
cmd-daemon = Manage the background daemon
cmd-account-register = Register a new account
cmd-account-delete = Delete your account, and all synced data
cmd-account-change-password = Change your password
cmd-account-link = Link your CLI sync account to your Hub account
arg-account-login-key = The encryption key for your account. Falls back to `ATUIN_ENCRYPTION_KEY`, then a prompt
arg-account-login-reset-store = Delete all of your synced data and start over with this machine's key. Use this only if you've completely lost your key and can't recover it from any machine
arg-account-login-token = An Atuin Hub API token to log in with instead of a username and password, or `-` to read it from stdin
arg-totp-code = The two-factor authentication code for your account, if any
cmd-config-get = Get a configuration value from your config.toml file or after defaults and overrides are applied
cmd-config-set = Set a configuration value in your config.toml file
cmd-config-print = Print all configuration values from your config.toml file in TOML format
    .long =
        Print all configuration values from your config.toml file in TOML format

        If a key is provided, only print the value of that key and all its children
cmd-config-check = Check your configuration for settings that Atuin does not recognize
    .long =
        Check your configuration for settings that Atuin does not recognize

        Atuin ignores settings it doesn't recognize. This command checks if your config
        contains any unrecognized settings, and prints them and exits with an error if so.
cmd-config-enable = Turn on a feature that Atuin is still trying out
cmd-config-types = Print the Luau types of atuin.lua and .atuin.lua config files, for your editor
    .long =
        Print the Luau types of atuin.lua and .atuin.lua config files, for your editor. The types
        are for files that start with `-- atuin:version=1`.

        Given a directory, write the types there instead, with those of the modules a config file
        may require, such as `@atuinsh/git`. Then print the luau-lsp settings that read them, so
        that a config file checks and completes as you write it.
arg-config-types-dir = The directory to write the types to, which is created if it's missing
config-types-written = Wrote the types to { $dir }: { $files }.
config-types-settings = For luau-lsp, add the definitions to your editor's settings:
config-types-luaurc = Then add this alias to a .luaurc at or above your config files, such as one in your home directory, so that `require("@atuinsh/git")` resolves:
cmd-workspace = Set up the .atuin.lua config file of a project
cmd-workspace-init = Create a .atuin.lua workspace config file in the current directory
    .long =
        Create a .atuin.lua config file in the current directory.

        Pass --org to name the organization that owns this workspace without being asked. It won't
        replace an atuin.lua or .atuin.lua that's already there.
arg-workspace-init-org = The organization to share the threads with, by slug. Without it, you're asked, and an empty answer shares them with none.
prompt-workspace-org = The organization that owns this project, by slug, or nothing for none:
workspace-init-created = Created { $path }
cmd-workspace-org = Show which organization the threads in a directory are shared with, and the config file that decides it
arg-workspace-org-dir = The directory to look up, the current one by default
arg-workspace-org-style = How the answer is printed
workspace-org-none = No config file shares the threads in { $dir }.
workspace-org-nobody = { $path } keeps the threads in { $dir } to you.
workspace-org-shared = { $path } shares the threads in { $dir } with { $org }.
arg-config-get-key = The configuration key to get
arg-config-get-resolved = Print the value after defaults and overrides are applied
arg-config-get-verbose = Print both the config file value and the resolved value
arg-config-set-key = The configuration key to set
arg-config-set-value = The value to set
arg-config-set-the-type = Store value as an explicit type
arg-config-set-force = Set the key even if Atuin does not recognize it
value-config-set-the-type-auto = Automatically determine the type of the value
value-config-set-the-type-string = Store value as a string
value-config-set-the-type-boolean = Store value as a boolean
value-config-set-the-type-integer = Store value as an integer
value-config-set-the-type-float = Store the value as a float

threads-offer = Enable threads?
threads-offer-description = Atuin records your coding agents' threads (Claude Code, Codex, opencode and Pi), so you can search them and resume them here or on another machine. They're encrypted and synced like your history.
threads-enabled = Threads are on: threads your agents work in from now on are captured.
threads-import = Import past threads?
threads-import-description = Bring in the threads your agents already have on this machine too.
threads-import-tools = Tool calls are included.
threads-import-later = Run 'atuin threads import' any time to import past threads.
threads-no-daemon = The Atuin daemon couldn't be started: { $error }
    Start it, then run 'atuin threads import' to import past threads.
threads-import-failed = Couldn't import past threads: { $error }
    Run 'atuin threads import' to try again.
threads-failed = Couldn't enable threads: { $error }
arg-config-print-key = Print the value of a specific key and all its children
arg-daemon-daemonize = Internal flag for daemonization
arg-daemon-show-logs = Also write daemon logs to the console (useful for debugging)
cmd-daemon-start = Start the daemon server
arg-daemon-start-force = Force start: kill existing daemon process and reset the socket
cmd-daemon-status = Show the daemon's current status
cmd-daemon-stop = Stop the daemon gracefully
cmd-daemon-restart = Restart the daemon (stop, then start in background)
value-dotfiles-alias-list-sort-by-name = Sort by alias name
value-dotfiles-alias-list-sort-by-value = Sort by alias value
cmd-dotfiles-alias-list = List all aliases
arg-dotfiles-list-sort-by = Sort results by field
arg-dotfiles-list-reverse = Sort in reverse (descending) order
arg-dotfiles-alias-list-name = Filter aliases by name (substring match)
arg-dotfiles-alias-list-value = Filter aliases by value (substring match)
value-dotfiles-var-list-sort-by-name = Sort by variable name
value-dotfiles-var-list-sort-by-value = Sort by variable value
cmd-dotfiles-var-list = List all variables
arg-dotfiles-var-list-name = Filter variables by name (substring match)
arg-dotfiles-var-list-value = Filter variables by value (substring match)
arg-dotfiles-var-list-exports-only = Show only exported variables
arg-dotfiles-var-list-shell-only = Show only non-exported (shell) variables
cmd-history-start = Begins a new command in the history
arg-history-start-cmd-env = Collects the command from the `ATUIN_COMMAND_LINE` environment variable, which does not need escaping and is more compatible between OS and shells
arg-history-start-author = Author of this command, eg `ellie`, `claude`, or `copilot`
arg-history-start-author-kind = Whether a human or an AI agent ran this command
    .long = 
        Whether a human or an AI agent ran this command

        Without it, Atuin makes a best guess.
arg-history-start-intent = Optional intent/rationale for running this command
arg-history-hook = Passed by shell hooks; this flag disables logging to avoid corrupting the terminal and to minimize the amount of time the command takes to run
cmd-history-end = Finishes a new command in the history (adds time, exit code)
cmd-history-tail = Stream history events from the daemon as they are received
cmd-history-list = List all items in history
arg-print0 = Terminate the output with a null, for better multiline support
arg-history-timezone = Display the command time in another timezone other than the configured default.
    .long = 
        Display the command time in another timezone other than the configured default.

        This option takes one of the following kinds of values:

        - the special value "local" (or "l") which refers to the system time zone
        - a time zone name (e.g. "Europe/Berlin")
        - an offset from UTC (e.g. "+9", "-2:30")
arg-history-list-format = Available variables: {"{"}command{"}"}, {"{"}directory{"}"}, {"{"}duration{"}"}, {"{"}user{"}"}, {"{"}host{"}"}, {"{"}author{"}"}, {"{"}intent{"}"}, {"{"}exit{"}"}, {"{"}time{"}"}, {"{"}session{"}"}, and {"{"}uuid{"}"}
    .long = 
        Available variables: {"{"}command{"}"}, {"{"}directory{"}"}, {"{"}duration{"}"}, {"{"}user{"}"}, {"{"}host{"}"}, {"{"}author{"}"}, {"{"}intent{"}"}, {"{"}exit{"}"}, {"{"}time{"}"}, {"{"}session{"}"}, and {"{"}uuid{"}"}

        Example: --format "{"{"}time{"}"} - [{"{"}duration{"}"}] - {"{"}directory{"}"}$\t{"{"}command{"}"}"
cmd-history-last = Get the last command that was run
arg-history-last-format = Available variables: {"{"}command{"}"}, {"{"}directory{"}"}, {"{"}duration{"}"}, {"{"}user{"}"}, {"{"}host{"}"}, {"{"}author{"}"}, {"{"}intent{"}"}, {"{"}time{"}"}, {"{"}session{"}"}, {"{"}uuid{"}"} and {"{"}relativetime{"}"}
    .long = 
        Available variables: {"{"}command{"}"}, {"{"}directory{"}"}, {"{"}duration{"}"}, {"{"}user{"}"}, {"{"}host{"}"}, {"{"}author{"}"}, {"{"}intent{"}"}, {"{"}time{"}"}, {"{"}session{"}"}, {"{"}uuid{"}"} and {"{"}relativetime{"}"}.

        Example: --format "{"{"}time{"}"} - [{"{"}duration{"}"}] - {"{"}directory{"}"}$\t{"{"}command{"}"}"
arg-history-style = Print each entry as JSON, with all of its fields
    .long = 
        Print each entry as JSON, with all of its fields.

        An entry has id, timestamp, duration_ns, exit, command, cwd, session, hostname, author, intent, deleted_at, shell and author_kind. Timestamps are RFC 3339 in UTC. While a command is still running, its exit and duration_ns are -1.
value-history-style-json = A single JSON array of history entries
value-history-style-ndjson = Newline-delimited JSON: one history entry per line
cmd-history-prune = Delete history entries matching the configured exclusion filters
arg-history-dry-run = List matching history lines without performing the actual deletion
cmd-history-dedup = Delete duplicate history entries (that have the same command, cwd and hostname)
arg-history-dedup-before = Only delete results added before this date, read in the configured timezone unless it carries an explicit offset
arg-history-dedup-dupkeep = How many recent duplicates to keep
arg-hook-agent = Which agent's hook format to parse (e.g., "claude-code")
cmd-import-auto = Import history for the current shell
cmd-import-shell = Import history from the { $shell } history file
cmd-import-zsh-hist-db = Import history from the zsh-histdb database
cmd-import-nu-hist-db = Import history from the nu history database
cmd-import-xonsh = Import history from xonsh json files
cmd-import-xonsh-sqlite = Import history from xonsh sqlite db
cmd-import-mcfly = Import history from the McFly database
arg-import-mcfly-file = Path to the McFly database. Defaults to the one that McFly uses
value-init-shell-zsh = Zsh setup
value-init-shell-bash = Bash setup
value-init-shell-fish = Fish setup
value-init-shell-nu = Nu setup
value-init-shell-xonsh = Xonsh setup
value-init-shell-powershell = PowerShell setup
cmd-kv-set = Set a key-value pair
arg-kv-set-key = Key to set
arg-kv-set-value = Value to store (reads from stdin if not provided)
arg-kv-namespace = Namespace for the key-value pair
cmd-kv-delete = Delete one or more key-value pairs
arg-kv-delete-keys = Keys to delete
cmd-kv-get = Retrieve a saved value
arg-kv-get-key = Key to retrieve
cmd-kv-list = List all keys in a namespace, or in all namespaces
arg-kv-list-namespace = Namespace to list keys from
arg-kv-list-all-namespaces = List all keys in all namespaces
cmd-kv-rebuild = Rebuild the KV store
cmd-output-search = Full-text search over captured command output
value-output-search-style-json = A single JSON array of match objects
value-output-search-style-ndjson = Newline-delimited JSON: one match object per line
arg-output-search-query = Words to search for; all must appear. Quote words to find them together, in that order. Use `--` before a query that starts with `-`
arg-output-search-limit = Maximum number of matches to return
arg-output-search-context = Show only the matching lines, with this many lines of context on either side; without it, each match's whole output
arg-output-search-style = How matches are rendered
arg-scripts-new-last = Use the last command as the script content
    .long = 
        Use the last command as the script content

        Optionally specify a number to use the last N commands
arg-scripts-new-no-edit = Skip opening editor when using --last
arg-scripts-run-var = Specify template variables in the format KEY=VALUE
    .long = 
        Specify template variables in the format KEY=VALUE

        Example: -v name=John -v greeting="Hello there"
arg-scripts-get-script = Display only the executable script with shebang
arg-scripts-edit-tags = Replace all existing tags with these new tags
arg-scripts-edit-no-tags = Remove all tags from the script
arg-scripts-edit-rename = Rename the script
arg-scripts-edit-no-edit = Skip opening editor
arg-search-cwd = Filter search result by directory
arg-search-exclude-cwd = Exclude directory from results
arg-search-exit = Filter by exit code; repeat to include any of the given codes
arg-search-exclude-exit = Exclude results with this exit code; repeat to exclude multiple codes
arg-search-before = Only include results added before this date
    .long = 
        Only include results added before this date.

        Read in the timezone from `--timezone` (or the configured one) unless it carries an explicit offset; relative phrases like "yesterday 3pm" are anchored there too.
arg-search-after = Only include results after this date; see `--before` for how it is interpreted
arg-search-limit = How many entries to return at most
arg-search-offset = Offset from the start of the results
arg-search-interactive = Open interactive search UI
arg-search-filter-mode = Allow overriding filter mode over config
arg-search-filter-modes = Ordered list of filter modes to search. With `--limit`, results from each mode are appended (higher-priority modes first) until the limit is reached or the modes are exhausted. Without `--limit`, searching stops at the first mode that returns a result.
arg-search-search-mode = Allow overriding search mode over config
    .long = 
        Allow overriding search mode over config

        Note: for non-interactive searches, "daemon-fuzzy" behaves like "fuzzy". "skim" used to behave like "fuzzy" in non-interactive searches too; it has since been removed but is still accepted here as an alias of "fuzzy".
arg-search-shell-up-key-binding = Marker argument used to inform atuin that it was invoked from a shell up-key binding (hidden from help to avoid confusion)
arg-search-keymap-mode = Notify the keymap at the shell's side
arg-search-human = Use human-readable formatting for time
arg-cmd-only = Show only the text of the command
arg-search-delete = Delete anything matching this query. Will not print out the match
    .long = 
        Delete anything matching this query. Will not print out the match.

        With --limit or --offset, delete only the entries in that window of the matches. The window counts every history entry, so it requires --include-duplicates. The window leaves out the history entry of this command. Run the same search without --delete to list the entries that it deletes.
arg-search-delete-it-all = Delete EVERYTHING!
arg-search-reverse = Reverse the order of results, oldest first
arg-search-timezone = 
    Timezone to display command times in and to interpret `--before`/`--after` in, instead
    of the configured default.
    .long = 
        Timezone to display command times in and to interpret `--before`/`--after` in, instead
        of the configured default.

        This option takes one of the following kinds of values:

        - the special value "local" (or "l") which refers to the system time zone
        - a time zone name (e.g. "Europe/Berlin")
        - an offset from UTC (e.g. "+9", "-2:30")
arg-search-format = Available variables: {"{"}command{"}"}, {"{"}directory{"}"}, {"{"}duration{"}"}, {"{"}user{"}"}, {"{"}host{"}"}, {"{"}time{"}"}, {"{"}exit{"}"} and {"{"}relativetime{"}"}
    .long = 
        Available variables: {"{"}command{"}"}, {"{"}directory{"}"}, {"{"}duration{"}"}, {"{"}user{"}"}, {"{"}host{"}"}, {"{"}time{"}"}, {"{"}exit{"}"} and {"{"}relativetime{"}"}.

        Example: --format "{"{"}time{"}"} - [{"{"}duration{"}"}] - {"{"}directory{"}"}$\t{"{"}command{"}"}"
arg-search-inline-height = Set the maximum number of lines Atuin's interface should take up
arg-search-author = Filter by author. Supports $all-user (non-agents), $all-agent, or literal names
    .long = 
        Filter by author. Supports $all-user (non-agents), $all-agent, or literal names.

        Can be specified multiple times.
arg-search-include-duplicates = Include duplicate commands in the output (non-interactive only)
arg-search-result-file = File name to write the result to (hidden from help as this is meant to be used from a script)
arg-search-shell = Filter by the shell that was used to run the command
    .long = 
        Filter by the shell that was used to run the command

        If passed multiple times, commands from any of the shells will be shown.

        `--shell ""` will include commands for which the shell is unknown.
arg-stats-period = Compute statistics for the specified period, leave blank for statistics since the beginning
    .long = Compute statistics for the specified period, leave blank for statistics since the beginning. See [this]({ $url }) for more details.
arg-stats-count = How many top commands to list
arg-stats-ngram-size = The number of consecutive commands to consider
arg-stats-filter-mode = Filter commands by scope [global, host, session, directory, workspace]
cmd-store-status = Print the current status of the record store
cmd-store-rebuild = Rebuild a store (eg atuin store rebuild history)
cmd-store-rekey = Re-encrypt the store with a new key (potential for data loss!)
cmd-store-compact = Rewrite every record in the compact on-disk encoding and reclaim space
cmd-store-purge = Delete all records in the store that cannot be decrypted with the current key
cmd-store-verify = Verify that all records in the store can be decrypted with the current key
cmd-store-push = Push all records to the remote sync server (one way sync)
cmd-store-pull = Pull records from the remote sync server (one way sync)
arg-store-pull-force = Force pull records
    .long = 
        Force pull records

        This will first wipe the local store, and then download all records from the remote
arg-store-pull-page = Page Size
    .long = 
        Page Size

        How many records to download at once. Defaults to 100
arg-store-tag = The tag to push (eg, 'history'). Defaults to all tags
arg-store-push-host = The host to push, in the form of a UUID host ID. Defaults to the current host
arg-store-push-force = Force push records
    .long = 
        Force push records

        This will override both host and tag, to be all hosts and all tags. First clear the remote store, then upload all of the local store
arg-store-push-page = Page Size
    .long = 
        Page Size

        How many records to upload at once. Defaults to 100
arg-store-rekey-key = The new key to use for encryption. Omit for a randomly-generated key
cmd-sync = Sync with the configured server
arg-sync-force = Force re-download everything
cmd-login = Login to the configured server
cmd-logout = Log out
cmd-register = Register with the configured server
cmd-key = Print the encryption key for transfer to another machine
arg-key-base64 = Switch to base64 output of the key
cmd-status = Display the sync status
arg-update-check = Check whether an update is available without installing it
arg-update-version = Update (or roll back) to a specific version, e.g. "18.9.0" or "18.9.0-nightly.1", instead of the channel's latest release
arg-update-prerelease = Update to the latest prerelease, as if `update_channel = "nightly"` were set
cmd-pty-proxy = PTY proxy for atuin
cmd-uuid = Generate a UUID
cmd-gen-completions = Generate shell completions
cmd-atuin = Magical shell history
arg-password = Your password, or `-` to read it from stdin. Falls back to `ATUIN_PASSWORD`, then a prompt
login-totp-required = A two-factor code is required. Pass it with --totp-code
account-password-stdin-failed = failed to read password from stdin
login-hub-authenticating = Authenticating with Atuin Hub...
login-hub-saving-session = Authentication complete, saving session token
login-key-verify-failed = could not verify encryption key against remote: { $error }
link-hub-open =
    { $instructions }
    { $url }
    Check the page shows the code { $code }.
daemon-deprecated = `atuin daemon` is deprecated, use `atuin daemon start`
daemon-indexing-threads = Indexing threads in the background
daemon-rebuilding-search-index = Rebuilding the daemon's search index in the background
daemon-not-running = Daemon is not running
daemon-stopped = Daemon stopped
daemon-may-be-stopping = Daemon may still be shutting down
daemon-restarting = Restarting daemon...
daemon-none-running = No daemon running
daemon-starting = Starting daemon...
daemon-replacing-unresponsive = Daemon isn't answering, replacing it...
daemon-restarted = Daemon restarted
config-unknown-keys = { $file } contains unrecognized settings: { $keys }
config-check-ok = { $file } has no unrecognized settings.
smolqlite-packing = Packing the threads database...
smolqlite-already-on = smolqlite is already enabled
smolqlite-not-adopted = the daemon didn't switch to the packed database. Retry with `atuin config enable smolqlite`
smolqlite-daemon-not-restarted = Could not restart the daemon ({ $error })
smolqlite-replacing = the threads index needs to be rebuilt. Run `atuin daemon restart` and try again
smolqlite-cancelled = packing cancelled. Nothing changed
smolqlite-already-running = another process is packing the threads database
smolqlite-no-database = no threads database found. Run `atuin setup --only --threads --daemon` and retry after Atuin captures a thread
smolqlite-no-space = packing requires { $needed } of disk space. Only { $available } is free
smolqlite-other-schema = the threads database needs an upgrade. Run `atuin daemon restart` and try again
smolqlite-unreadable = could not read the threads database. Nothing changed
smolqlite-failed = could not pack the threads database. Nothing changed
smolqlite-state-unreadable = could not check whether smolqlite is enabled
smolqlite-log = See the latest `{ $name }.*` file in `{ $dir }`
config-managed-daemon-restart-failed = could not restart the Atuin daemon: { $error }
import-banner =
            Atuin         
    ======================
              🌍          
           🐘🐘🐘🐘       
              🐢          
    ======================
import-start = Importing history...
import-detected-powershell = Detected PowerShell
import-detect-shell-failed = could not detect the current shell
import-run-with-shell = Please run atuin import <SHELL>.
import-list-shells = To view a list of shells, run atuin import.
import-detected-xonsh = Detected Xonsh
import-detected-xonsh-sqlite = Detected Xonsh (SQLite backend)
import-detected-zsh-histdb = Detected Zsh-HistDb, using :{ $path }
import-detected-zsh = Detected ZSH
import-detected-fish = Detected Fish
import-detected-bash = Detected Bash
import-detected-nu-histdb = Detected Nu-HistDb, using :{ $path }
import-detected-nushell = Detected Nushell
import-shell-unsupported = cannot import { $shell } history
import-from = Importing history from { $name }
import-complete = Import complete!
scripts-stdin-send-failed = failed to send input to script: { $error }
scripts-stdin-read-failed = failed to read from stdin: { $error }
scripts-exit-code = script exited with code { $code }
scripts-var-malformed = ignoring malformed variable specification: { $spec }
scripts-var-format-hint = Variables should be specified as KEY=VALUE
scripts-var-prompt = This script contains template variables that need values:
scripts-var-enter = Enter value for '{ $variable }':
scripts-var-read-failed = failed to read input for variable '{ $variable }'
scripts-none-found = No scripts found
scripts-updated = Script '{ $name }' updated successfully!
scripts-delete-cancelled = Deletion cancelled
scripts-deleted = Script '{ $name }' deleted successfully
update-checking = Checking for updates on the { $channel } channel...
update-run-hint = Run `atuin update` to install it
update-installing = Updating to atuin v{ $version }...
update-done = Updated atuin v{ $current } -> v{ $new_version } ({ $tag })
update-restart-shell = Restart your shell sessions to pick up the new version
update-up-to-date = atuin v{ $current } is up to date
doctor-broken-symlink = { $path } (${ $env_var }) is a broken symlink. This may cause issues with Atuin
doctor-openbsd = [System] OpenBSD is not officially supported.
doctor-zfs = [Filesystem] ZFS is known to have some issues with SQLite. Atuin uses SQLite heavily. If you are having poor performance, there are some workarounds here: https://github.com/atuinsh/atuin/issues/952
shadowed-config = { $legacy } is ignored, because { $active } exists and Atuin reads that instead. Move your settings into it, or delete it to go back to the old one
shadowed-data-dir = { $legacy } is ignored, because { $active } exists and Atuin uses that instead. If your history is in the old one, move the new one somewhere else to go back to it
doctor-shadowed-config = [Config] { shadowed-config }.
doctor-shadowed-data-dir = [Data] { shadowed-data-dir }.
doctor-bash-plugin = [Shell] If you are using Bash, Atuin requires that either bash-preexec or ble.sh (>= 0.4) be installed. An older ble.sh may not be detected. so ignore this if you have ble.sh >= 0.4 set up! Read more here: { $url }
doctor-blesh-integration = [Shell] Atuin and ble.sh seem to be loaded in the session, but the integration does not seem to be working. Please check the setup in .bashrc.
info-shadowed-config = { shadowed-config }
info-shadowed-data-dir = { shadowed-data-dir }
history-output-write-failed = failed to write history output: { $error }
history-format-error = format string caused a formatting error
history-format-error-special-chars = This may be due to an unsupported format string containing special characters.
history-format-error-check-syntax = Please check your format string syntax and ensure literal braces are properly escaped.
history-output-error = history output failed with the following error: { $error }
history-format-parse-failed = history formatting failed with the following error: { $error }
history-format-json-hint = It looks like you're trying to create JSON output.
history-format-json-escape = For JSON, you need to escape literal braces by doubling them:
history-format-json-example = Example: '{"{"}"command":"{"{"}command{"}"}","time":"{"{"}time{"}"}"{"}"}'
history-format-braces-hint = If your formatting string contains literal curly braces, you need to escape them by doubling:
history-format-braces-example = Use {"{"}{"{"} for literal {"{"} and {"}"}{"}"} for literal {"}"}
history-start-daemon-failed = failed to start history via the daemon; saving it locally instead: { $error }
history-end-daemon-failed = failed to end history via the daemon; ending it locally instead: { $error }
history-cancel-daemon-failed = failed to drop history via the daemon; dropping it locally instead: { $error }
history-tail-lagged = atuin daemon dropped { $dropped } history events; tail fell behind
history-prune-none = No entries to prune.
history-prune-found =
    { $count ->
        [one] Found 1 entry to prune.
       *[other] Found { $count } entries to prune.
    }
history-deleting = deleting { $id }
history-dedup-none = No duplicates to delete.
history-dedup-found =
    { $count ->
        [one] Found 1 duplicate to delete.
       *[other] Found { $count } duplicates to delete.
    }
history-dedup-keep-zero = "--dupkeep 0" would keep 0 copies of duplicate commands and thus delete all of them; use "atuin search --delete ..." if you really want that
store-pull-force = Forcing local overwrite!
store-pull-clear = Clearing local store
store-pull-reset-failed = failed to rebuild threads from what the pull left in the store: { $error }
store-pull-downloaded = Downloaded { $count } records
store-verify-start = Verifying local store can be decrypted with the current key
store-verify-done = Local store encryption verified OK
store-verify-failed = failed to verify local store encryption: { $error }
store-rekey-specified-key = Re-encrypting store with specified key
store-rekey-generated-key = Re-encrypting store with freshly-generated key
store-rekey-saving-key = Store rewritten. Saving new key
store-push-force = Forcing remote store overwrite!
store-push-clear = Clearing remote store
store-push-uploaded = Uploaded { $count } records
store-threads-invalidate-failed = failed to schedule a rebuild of the threads index: { $error }
store-compact-done = Rewrote { $count } records
store-rebuild-threads = The daemon is rebuilding the threads index
sync-build-history-failed = failed to build history: { $error }
sync-build-kv-failed = failed to build kv: { $error }
sync-build-scripts-failed = failed to build scripts: { $error }
sync-rebuild-search-index-failed = failed to rebuild the daemon's search index: { $error }
sync-build-threads-failed = failed to build threads: { $error }
init-pty-proxy-unsupported-shell = pty_proxy.enabled is set, but atuin pty-proxy does not support this shell
init-pty-proxy-not-built = pty_proxy.enabled is set, but this build of atuin does not include pty-proxy support
init-paths-broken = settings paths are broken, so atuin shell hooks are disabled; run `atuin doctor` to diagnose
wrapped-history-empty =
    Atuin didn't find any history from { $year }.
    Maybe 'atuin import' could help you import your previous history 🪄
stats-witching-hour =
    { $count ->
        [one] 🕒 Witching hour: 1 command between 3 and 4am
       *[other] 🕒 Witching hour: { $count } commands between 3 and 4am
    }
trick-or-treat-trick = 🎃 Trick! Here lies a command you used to love:
trick-or-treat-treat =
    { $runs ->
        [1] 🍬 Treat! You ran this once, on { $date } in { $cwd }, and never again:
       *[other] 🍬 Treat! You ran this twice, last on { $date } in { $cwd }, and never again:
    }
trick-or-treat-treat-nowhere =
    { $runs ->
        [1] 🍬 Treat! You ran this once, on { $date }, and never again:
       *[other] 🍬 Treat! You ran this twice, last on { $date }, and never again:
    }
trick-or-treat-closed = 🎃 The porch light is off. Come back in the two weeks before Halloween.
trick-or-treat-empty = 👻 Nothing in your bag yet. Come back once your history has a few skeletons in it.
trick-or-treat-rip = R.I.P.
trick-or-treat-runs = { $runs } runs
setup-settings-updated = Settings updated successfully
setup-no-changes = No settings changed
search-keymap-invalid-key = invalid key in keymap config: { $key }: { $error }
search-keymap-invalid-binding = invalid binding for { $key } in keymap config: { $error }
search-delete-needs-query = --delete needs a query to match the entries that it deletes, or --limit to delete only the newest entries. To delete all of your history, pass --delete-it-all.
search-delete-it-all-with-query = --delete-it-all deletes all of your history, so it doesn't take a query. To delete only the entries that match a query, pass --delete.
search-delete-window-needs-duplicates = --delete with --limit or --offset counts every history entry, including repeated runs of a command, so it requires --include-duplicates. Run the same search with --include-duplicates and without --delete to list the entries that it deletes.
client-internal-decoy = this command is not meant to be accessed directly
desktop-capture-session-no-executable = could not find the path of this `atuin` executable
desktop-capture-session-path-not-utf8 = the path of this `atuin` executable, { $path }, is not valid UTF-8, so a login file cannot name it
desktop-capture-session-multiline-atuin = the path of this `atuin` executable contains a line break, so a login file cannot name it
desktop-capture-session-multiline-env = `{ $name }` contains a line break, so a login file cannot name it
desktop-capture-session-no-home = could not find your home directory
desktop-capture-session-read-failed = could not read { $path }
desktop-capture-session-write-failed = could not write { $path }
desktop-capture-session-changed = { $path } changed after setup read it, so setup left it as it is
desktop-capture-logins-started =
    changed { $count ->
        [one] 1 file
       *[other] { $count } files
    } so that capture starts at each login
desktop-capture-logins-stopped =
    took the start of capture out of { $count ->
        [one] 1 file
       *[other] { $count } files
    } that sessions read at login
desktop-capture-logins-start-failed = could not start capture at login: { $error }
desktop-capture-logins-stop-failed = could not stop capture at login: { $error }
desktop-capture-logins-unknown-shell = setup doesn't know your login shell. If your login shell doesn't read any of the files that setup changed, add these two lines to its login file: `{ $marker }` and `{ $line }`
desktop-capture-logins-zdotdir-unknown = Zsh didn't say where its `ZDOTDIR` is, so setup wrote { $path }. If your `.zshenv` sets `ZDOTDIR`, move the block that setup added to the `.zprofile` in that directory
desktop-capture-logins-block-after-exec = setup couldn't tell where the `exec` statement of { $path } starts, so setup added its block at the end of the file. Sessions that the `exec` starts don't run the block. To capture in those sessions, move the line `{ $marker }` and the line after it above the `exec` statement
desktop-capture-logins-foreign-autostart = setup didn't write { $path }, so setup left the file alone and didn't install its autostart entry. Capture may start late in desktop sessions, or not at all in a session that doesn't read your login files. To install the entry, move the file away and run `atuin setup` again
desktop-capture-logins-config-home = this session sets `XDG_CONFIG_HOME` to { $path }, so setup wrote { $files } there. Your login files don't seem to set `XDG_CONFIG_HOME`, and a login that doesn't set it looks in `~/.config` instead. If your logins set it elsewhere, you can ignore this note
desktop-capture-toolkit-turned-on = turned the toolkit-accessibility setting on
desktop-capture-toolkit-turned-off = turned the toolkit-accessibility setting back off
desktop-capture-toolkit-left-alone = left the toolkit-accessibility setting alone, because GSettings doesn't have a dconf backend that would keep the setting
desktop-capture-toolkit-run-failed = could not run gsettings
desktop-capture-toolkit-set-failed = gsettings failed: { $error }
desktop-capture-toolkit-record-failed = could not record the old value of toolkit-accessibility in { $path }
desktop-capture-toolkit-no-home = could not find Atuin's home directory, where setup records the old value of toolkit-accessibility
desktop-capture-hiding-session = this session sets { $assignment }, which keeps applications from exposing their content
desktop-capture-hiding-file = { $path } sets { $assignment }, which keeps applications from exposing their content in the sessions that read the file
desktop-capture-hiding-session-overridden = this session sets { $assignment }. From the next login on, the files that start capture override it
desktop-capture-hiding-file-overridden = { $path } sets { $assignment }, and the files that start capture override it
desktop-capture-signing-copy-failed = could not sign a copy of the desktop capture helper
desktop-capture-status-unsigned = Desktop capture doesn't start without a certificate of its own. Run `atuin setup` to create one.
desktop-capture-other-daemon = The daemon was started by { $program } (Atuin { $build }), { $capture ->
        [yes] another build with desktop capture.
       *[no] which doesn't have desktop capture.
    }
desktop-capture-other-daemon-unnamed = The daemon is running Atuin { $build }, { $capture ->
        [yes] another build with desktop capture.
       *[no] which doesn't have desktop capture.
    }
desktop-capture-path-runs-daemon = That `atuin` comes first on PATH, so it will replace the daemon again after your next command.
desktop-capture-path-runs-other = Desktop capture will stop after your next command, because PATH runs { $path }, another `atuin`, which replaces the daemon.
desktop-capture-path-runs-this = PATH runs this `atuin`, so something other than your PATH ran { $program }. For example, a terminal that was open before PATH changed still runs it. If desktop capture stops again, close the terminals that are older than that change.
desktop-capture-path-fix = To keep desktop capture running, rename { $path }, or put { $dir } first on PATH. Then open a new terminal, because a terminal that is already open keeps its old PATH.
desktop-capture-path-fix-brew = To keep desktop capture running, run `brew unlink { $formula }`, or put { $dir } first on PATH. Then open a new terminal, because a terminal that is already open keeps its old PATH. `brew unlink` removes only the link { $path }, and Homebrew keeps the package installed.
desktop-capture-path-fix-this-dir = the directory of this `atuin`
desktop-capture-brew-service = A `brew services` job runs Homebrew's `atuin` as the daemon. launchd starts the job at each login and again whenever the job's daemon exits. As a result, Homebrew's daemon takes over once the daemon of this `atuin` stops, and desktop capture will stop. To use desktop capture, stop the job with `brew services stop { $formula }`. The Homebrew package will stay installed.
desktop-capture-replacing-daemon = Replacing the daemon with this `atuin`, { $program }.
doctor-desktop-capture-conflict = [Desktop capture] { $explanation }
desktop-capture-conflict = { $explanation }
cmd-desktop-capture = Control desktop capture and read what it stored
cmd-desktop-capture-status = Show whether desktop capture is running, and how much it stored
cmd-desktop-capture-stop = Stop desktop capture until `atuin desktop-capture start`
cmd-desktop-capture-start = Resume desktop capture after `atuin desktop-capture stop`
cmd-desktop-capture-log = List the most recent segments, with their ids
arg-desktop-capture-log-limit = The maximum number of segments to list
arg-desktop-capture-log-kind = Only the segments of these kinds, separated by commas
arg-desktop-capture-list-style = How to print the listing
value-desktop-capture-list-style-table = A table with a header, for reading
value-desktop-capture-list-style-json = A JSON array of the entries, with their exact times
value-desktop-capture-list-style-ndjson = One JSON object per entry, on a line of its own
cmd-desktop-capture-search = Search the text, applications, and titles of captured windows and notifications
arg-desktop-capture-search-query = Words that every hit must contain, ignoring case
arg-desktop-capture-search-app = Only the windows and notifications of this application, ignoring case
arg-desktop-capture-search-kind = Only the segments of these kinds, separated by commas
arg-desktop-capture-search-after = Only windows that were open after this time and notifications that arrived after this time: an RFC 3339 time, a duration back from now, or a day. For example, "2h", "1d 12h", "today", "yesterday", or "3 days ago". A day means the start of that day
arg-desktop-capture-search-before = Only windows that were open before this time and notifications that arrived before this time, in the same forms as `--after`. A day means the start of that day, so "today" excludes today
arg-desktop-capture-search-limit = The maximum number of windows and notifications to list, up to 100
arg-desktop-capture-search-style = How to print the hits
value-desktop-capture-search-style-json = A JSON array of the hits
value-desktop-capture-search-style-ndjson = One JSON object per hit, on a line of its own
desktop-capture-search-empty-query = the search needs at least one word
desktop-capture-search-no-hits = No captured window, dialog, or notification matches.
desktop-capture-search-ago = { $age } ago
cmd-desktop-capture-delete = Delete the captured windows and notifications of an application, of a time range, with one id, or all of them
arg-desktop-capture-delete-app = Delete only the windows and notifications of this application, ignoring case
arg-desktop-capture-delete-after = Delete only the windows that were open after this time, and the notifications that arrived after it: an RFC 3339 time, a duration back from now, or a day. For example, "2h", "1d 12h", "today", "yesterday", or "3 days ago". A day means the start of that day
arg-desktop-capture-delete-before = Delete only the windows that were open before this time, and the notifications that arrived before it, in the forms of `--after`. A day means the start of that day, so "today" leaves out today
arg-desktop-capture-delete-all = Delete everything that desktop capture stored
arg-desktop-capture-delete-id = Delete the segment with this id, as `log` lists it, or the whole segment containing a snapshot id from `search` or `snapshots`
arg-desktop-capture-delete-yes = Delete without asking
desktop-capture-delete-nothing = No captured window or notification matches, so there is nothing to delete.
desktop-capture-delete-preview =
    Found { $segments ->
        [one] 1 window segment
       *[other] { $segments } window segments
    } and { $notifications ->
        [one] 1 notification
       *[other] { $notifications } notifications
    }, from { $from } to { $to }.
desktop-capture-delete-preview-damaged =
    Found { $damaged ->
        [one] 1 damaged segment or record
       *[other] { $damaged } damaged segments or records
    }, which the deletion also removes.
desktop-capture-delete-preview-segment = Found the { $kind } segment { $id } of { $app }, titled "{ $title }", from { $from } to { $to }.
desktop-capture-delete-preview-open-segment = Found the { $kind } segment { $id } of { $app }, titled "{ $title }", open since { $from }.
desktop-capture-delete-open-windows = If desktop capture is running, it will read open windows again after the deletion. Close any window that still shows what you want to delete, or run `atuin desktop-capture stop` first.
desktop-capture-delete-confirm = Delete them?
desktop-capture-delete-confirm-one = Delete it?
desktop-capture-delete-needs-terminal = the deletion needs confirmation, but there isn't a terminal to ask. Pass `--yes` to delete without asking
desktop-capture-delete-declined = Deleted nothing.
desktop-capture-delete-done =
    Deleted { $segments ->
        [one] 1 segment
       *[other] { $segments } segments
    }.
desktop-capture-delete-done-orphans =
    Deleted { $orphans ->
        [one] 1 damaged record
       *[other] { $orphans } damaged records
    } that no segment listed.
desktop-capture-delete-undecided =
    Warning: { $undecided ->
        [one] 1 damaged segment or record stayed
       *[other] { $undecided } damaged segments or records stayed
    } in the store, because the damage hides whether they belong to the application. `atuin desktop-capture delete --all` removes them.
desktop-capture-delete-notes =
    The files of the desktop capture store and of its search index no longer hold the deleted content.
    If desktop capture is running, a window that still shows deleted content will be captured again.
    Copies outside desktop capture stay where they are. For example, recorded terminal output and agent threads keep what they recorded.
cmd-desktop-capture-show = Print the text of a snapshot, of a segment's latest snapshot, or of a notification
arg-desktop-capture-show-id = The id of a snapshot, as `search` and `snapshots` list it, or of a segment, as `log` lists it
arg-desktop-capture-show-segment = The id of a segment, as `log` lists it, or of one of its snapshots, as `search` lists it
arg-desktop-capture-show-first = Print the segment's first snapshot instead
arg-desktop-capture-show-snapshot = Print this snapshot of the segment instead
desktop-capture-show-snapshot = Snapshot { $record }
cmd-desktop-capture-snapshots = List every snapshot of a segment, with the ids that `show` takes
cmd-desktop-capture-stats = Show the store's totals, and each application's segments of the last 24 hours
cmd-desktop-capture-apps = List the running applications that expose readable content, and add them to the apps setting
arg-desktop-capture-apps-write = Add the applications to the configuration's list without asking. This flag refuses to replace `apps = "all"`
desktop-capture-apps-write-refuses-all = `--write` only adds to a list, and `desktop_capture.apps` is "all", which captures every application already. Run `atuin desktop-capture apps` in a terminal to replace "all" with this list
arg-desktop-capture-apps-no-write = Print the apps setting without writing it into the configuration
desktop-capture-apps-pipe-failed = could not open a pipe for the desktop capture helper
desktop-capture-apps-wait-failed = could not wait for the desktop capture helper
desktop-capture-apps-read-failed = could not read the applications that the desktop capture helper found
desktop-capture-apps-nothing-new = The configuration selects or excludes each of these applications already.
desktop-capture-apps-adds = This list adds { $names } to `desktop_capture.apps`:
desktop-capture-apps-narrows = `desktop_capture.apps` is "all". This list captures only the applications in it:
desktop-capture-apps-confirm-add = Write the list into the configuration?
desktop-capture-apps-confirm-narrow = Capture only these applications instead of every application?
desktop-capture-apps-written = Wrote the list into the configuration. A running daemon will apply the list by itself.
desktop-capture-apps-declined = The configuration stays as it is.
desktop-capture-apps-unwritten = To capture these applications, put this line into the [desktop_capture] section of the Atuin configuration, or run `atuin desktop-capture apps --write`.
desktop-capture-apps-unwritten-narrow = To capture only these applications, put this line into the [desktop_capture] section of the Atuin configuration, or run `atuin desktop-capture apps` in a terminal.
cmd-desktop-capture-doctor = List the running applications and what each one exposes
arg-desktop-capture-doctor-outline = Print the role tree of this application's windows instead, without any text
desktop-capture-bad-time = could not read { $flag } "{ $time }": { $error }
desktop-capture-future-start = { $flag } "{ $time }" is later than now
desktop-capture-empty-range = `--before` must be later than `--after`
desktop-capture-empty-from-default-start = `--before` must be later than { $start }, which is where the range starts if `--after` isn't given
desktop-capture-daemon-failed = the daemon could not answer the desktop capture request
desktop-capture-certificate-missing = the desktop capture helper runs only as a copy that a certificate of its own signs, and that certificate is missing: run `atuin setup` to create it
desktop-capture-helper-missing = the desktop capture helper is missing: there is no file at { $path }. Build Atuin with `--features desktop-capture`, or set `helper_path` in the [desktop_capture] section of the config to the helper's path
desktop-capture-access-check-failed = the desktop capture helper could not check the Accessibility permission: { $status }
desktop-capture-access-request-wait = could not wait for the desktop capture helper
desktop-capture-access-request-failed = the request for the Accessibility permission ended without a grant: { $status }
desktop-capture-helper-failed = could not run the desktop capture helper at { $path }
desktop-capture-stop-unreached = could not reach the daemon, so desktop capture will stop when the daemon next starts
desktop-capture-start-disabled = Desktop capture can't start: it is off, because `enabled` in the [desktop_capture] section of the config isn't `true`. Set `enabled = true` there, or run `atuin setup --desktop-capture`.
desktop-capture-start-no-apps = Desktop capture can't start because the `apps` setting in `[desktop_capture]` doesn't select any application. Set `apps = "all"` in `[desktop_capture]`, or run `atuin setup` to choose the applications.
desktop-capture-stopped = Desktop capture stopped. It will stay stopped across daemon restarts until `atuin desktop-capture start`.
desktop-capture-state-unknown = Desktop capture: in a state that this client does not know
desktop-capture-state-disabled = Desktop capture: off. Run `atuin setup --desktop-capture` to turn it on.
desktop-capture-state-no-apps = Desktop capture: on, but no application is selected. Set `apps = "all"` in [desktop_capture], or run `atuin desktop-capture apps` to add the applications that expose their content.
desktop-capture-state-stopped = Desktop capture: stopped. Run `atuin desktop-capture start` to resume.
desktop-capture-state-starting = Desktop capture: starting
desktop-capture-state-running = Desktop capture: running
desktop-capture-state-needs-permission = Desktop capture: waiting for permission to read the desktop. Run `atuin setup` to grant it.
desktop-capture-state-no-desktop = Desktop capture: waiting for a desktop session to start
desktop-capture-state-screen-locked = Desktop capture: paused while the screen is locked
desktop-capture-state-failed = Desktop capture: failed: { $error }
desktop-capture-status-stopped = Stopped: capture stays off until you run `atuin desktop-capture start`.
desktop-capture-status-segments = Segments:     { $count }
desktop-capture-status-records = Records:      about { $count }
desktop-capture-kind-unknown = unknown
desktop-capture-kind-active = active
desktop-capture-kind-dialog = dialog
desktop-capture-kind-background = background
desktop-capture-kind-notification = notification
desktop-capture-column-id = id
desktop-capture-column-secs = secs
desktop-capture-column-kind = kind
desktop-capture-column-app = app
desktop-capture-column-snapshots = snaps
desktop-capture-column-snapshots-long = snapshots
desktop-capture-column-segments = segments
desktop-capture-column-title = title
desktop-capture-column-secs-in = secs in
desktop-capture-column-trigger = trigger
desktop-capture-column-nodes = nodes
desktop-capture-column-content = content
desktop-capture-content-changed = changed
desktop-capture-content-same = same
desktop-capture-stats-segments = segments:      { $count }
desktop-capture-stats-segments-unknown = segments:      unknown
desktop-capture-stats-records = records:       about { $count }
desktop-capture-stats-records-unknown = records:       unknown
desktop-capture-stats-recent = last 24 hours:
desktop-capture-stats-recent-segments = segments:      { $count }
desktop-capture-stats-recent-notifications = notifications: { $count }
desktop-capture-stats-by-app = last 24 hours, by application:
