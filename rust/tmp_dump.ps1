$env:TSSH_PICKER_DUMP = '1'
if ($args.Count -gt 0) { $env:TSSH_LANG = $args[0] }
& 'C:\Users\dev\Documents\code\trzsz-ssh\rust\target\debug\tssh.exe'
