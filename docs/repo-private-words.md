# Repository private words

An operator can maintain a separate private-word list for each local Git repository.
Linked worktrees share the same list. Keep the Zodchi home under operator control;
the repository must not be able to change it.

Obtain Git's absolute common directory with `git rev-parse --path-format=absolute
--git-common-dir`, physically canonicalize it (for example, with Node's
`fs.realpathSync.native`), and hash the UTF-8 path string with SHA-256 without a
newline. On Windows, convert a verbatim UNC prefix to an ordinary UNC prefix and
remove the ordinary verbatim prefix. Use the lowercase hexadecimal digest as the
directory name under `repo-private-words` in Zodchi home. Place the UTF-8 list in
that directory as `private-words.txt`. The registry, slot and list must be real
directories and a regular file, not links or reparse points. Do not print the list.

From the checkout, this Node command prints only its slot key:

```text
node -e "const fs=require('fs'), cp=require('child_process'), crypto=require('crypto'); let p=fs.realpathSync.native(cp.execFileSync('git',['rev-parse','--path-format=absolute','--git-common-dir'],{encoding:'utf8'}).replace(/\r?\n$/,'')); if(process.platform==='win32'){if(p.startsWith('\\\\?\\UNC\\'))p='\\\\'+p.slice(8);else if(p.startsWith('\\\\?\\'))p=p.slice(4)} console.log(crypto.createHash('sha256').update(p,'utf8').digest('hex'))"
```

Create `repo-private-words/<printed-key>` under the operator's Zodchi home, then
place the list in that slot using a private editor or file transfer. Zodchi home
is the configured `ZODCHI_HOME` when present, otherwise the default home used by
the program. Do not add this list to the checkout.

An explicit `ZODCHI_DENYLIST` takes precedence. If there is no repository slot,
the optional `private-words.txt` in Zodchi home remains the fallback. A run pins
the selected file and its bytes. Update the list before starting a new run; to
resume an interrupted run, restore its original bytes and selection. Changing an
override cannot substitute another list. Moving or cloning a repository changes
its common-directory identity: compute the new key and enrol the list again.

Before publishing, independently confirm the intended list exists, is a regular
file and is readable as UTF-8. Pass that exact path as `ZODCHI_DENYLIST` in the
child environment when running `node scripts/check.mjs` in the intended checkout.
The checker does not resolve repository slots or enforce a run binding. If an
`upstream` remote activates `.zodchi/allowed-words.txt`, independently scan words
excluded by that file. A green checker result alone does not establish parity with
the run's selected list.
