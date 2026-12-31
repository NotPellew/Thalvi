------------------------------- MODULE ConfigSave -------------------------------
(* Concurrent writers of the desktop config, as crates/thalvi-app/src/settings.rs
   (Store::save, write_atomically, write_private), settings/keys.rs (Store::replace), settings/words.rs
   (Store::write_with, Store::merge_words), commands.rs (save),
   app.rs (AppState::remember, AppState::apply) and agent.rs (settings_set) do it.
   Each action is one file-system call, one lock of AppState::config, or one
   channel send. SKILL.md maps them. *)
EXTENDS Naturals, Sequences

CONSTANTS FormSaves, SwitchFlips, Merges, MainThread,
          Serialized, SnapshotOutsideLock, AgentMergeOutsideLock, SettingsMergeOutsideLock, ApplyOutsideLock,
          MergeOutsideLock, KeepsWordsOnFailure, RenameBeforeWrite

Ops == FormSaves \cup SwitchFlips \cup Merges
MaxInode == 1 + 3 + 2      \* the file at start, one temporary per config writer, one put back per form save
\* A form save sets its own fields and carries the others over from the config it read
\* (settings.rs `merged`, used by commands.rs `settings_patch` and agent.rs `plan_over`).
\* The lists live in words.json, all other fields in desktop.json.
Fields == {"look", "mic", "words"}
ConfigFields == {"look", "mic"}
\* The Settings save patches the look and the lists, the agent the microphone; a merge of the
\* other computers' files changes the lists.
FieldsOf(o) == CASE o \in Merges -> {"words"}
                 [] o = "A" -> {"mic"}
                 [] OTHER -> {"look", "words"}
Initial == [form |-> [f \in Fields |-> "f0"], switch |-> FALSE]
Empty == [form |-> [f \in Fields |-> "empty"], switch |-> FALSE]   \* created, nothing written yet
Unused == [form |-> [f \in Fields |-> "none"], switch |-> FALSE]

VARIABLES
    pc,         \* index of each writer's next step in Flow(o)
    failed,     \* the writer's save returned an error
    mem,        \* AppState::config
    engine,     \* the form the engine got last through Control::Apply
    book,       \* the lists words.json holds; each write replaces that file in one step
    path,       \* inode desktop.json names
    tmp,        \* inode desktop.json.tmp names, 0 for none
    inodes,     \* inode -> content, Empty or Unused
    nextInode,
    fd,         \* the inode each writer opened
    content,    \* what each writer validated and serialized
    lock,       \* who holds the one lock of the Serialized design, or "nobody"
    lastField,   \* per form field, the last form save or merge that set it and reported success
    lastSwitch  \* the switch of the last switch flip that reported success

vars == <<pc, failed, mem, engine, book, path, tmp, inodes, nextInode, fd, content,
          lock, lastField, lastSwitch>>

\* The agent's `settings_set` and the Settings window's `settings_patch` merge their patch inside
\* `SyncedConfig::save_form`'s lock; the mutations build the form first, as the agent did before
\* its repair and as the window did when it sent the whole form it had last read.
ReadsBeforeLock(o) ==
    SnapshotOutsideLock \/ (AgentMergeOutsideLock /\ o = "A") \/ (SettingsMergeOutsideLock /\ o = "S")
    \/ (MergeOutsideLock /\ o \in Merges)

Flow(o) ==
    (IF Serialized /\ ~ReadsBeforeLock(o) THEN <<"lock">> ELSE <<>>)
    \o <<"snap">>
    \o (IF Serialized /\ ReadsBeforeLock(o) THEN <<"lock">> ELSE <<>>)
    \o (IF o \in FormSaves \cup Merges THEN <<"words">> ELSE <<>>)
    \o (IF o \in Merges THEN <<>>
        ELSE IF RenameBeforeWrite THEN <<"rmtmp", "create", "rename", "write">>
                                  ELSE <<"rmtmp", "create", "write", "rename">>)
    \o (IF Serialized /\ ApplyOutsideLock THEN <<"unlock">> ELSE <<>>)
    \o <<"apply">>
    \o (IF o \in FormSaves \cup Merges THEN <<"send">> ELSE <<>>)
    \o (IF Serialized /\ ~ApplyOutsideLock THEN <<"unlock">> ELSE <<>>)

Step(o) == IF pc[o] <= Len(Flow(o)) THEN Flow(o)[pc[o]] ELSE "done"
Finished(o) == Step(o) = "done" \/ failed[o]
Started(o) == pc[o] > 1 \/ failed[o]

\* Settings saves and tray switches run on the main thread, one at a time.
MayRun(o) ==
    /\ ~Finished(o)
    /\ (pc[o] = 1 /\ o \in MainThread) =>
          \A other \in MainThread \ {o} : ~Started(other) \/ Finished(other)

Advance(o) == pc' = [pc EXCEPT ![o] = pc[o] + 1]

\* Store::write_with puts words.json back when desktop.json could not be written, Store::replace
\* when the item of a removed API key could not be deleted.
Fail(o) ==
    /\ failed' = [failed EXCEPT ![o] = TRUE]
    /\ book' = IF o \in FormSaves /\ ~KeepsWordsOnFailure THEN mem.form["words"] ELSE book
    /\ lock' = IF lock = o THEN "nobody" ELSE lock

Init ==
    /\ pc = [o \in Ops |-> 1]
    /\ failed = [o \in Ops |-> FALSE]
    /\ mem = Initial
    /\ engine = Initial.form
    /\ book = Initial.form["words"]
    /\ path = 1
    /\ tmp = 0
    /\ inodes = [i \in 1..MaxInode |-> IF i = 1 THEN Initial ELSE Unused]
    /\ nextInode = 2
    /\ fd = [o \in Ops |-> 0]
    /\ content = [o \in Ops |-> Initial]
    /\ lock = "nobody"
    /\ lastField = [f \in Fields |-> "f0"]
    /\ lastSwitch = Initial.switch

Lock(o) ==
    /\ MayRun(o)
    /\ Step(o) = "lock" /\ lock = "nobody"
    /\ lock' = o
    /\ Advance(o)
    /\ UNCHANGED <<failed, mem, engine, book, path, tmp, inodes, nextInode, fd, content,
                   lastField, lastSwitch>>

Unlock(o) ==
    /\ MayRun(o)
    /\ Step(o) = "unlock"
    /\ lock' = "nobody"
    /\ Advance(o)
    /\ UNCHANGED <<failed, mem, engine, book, path, tmp, inodes, nextInode, fd, content,
                   lastField, lastSwitch>>

\* SyncedConfig::save_form reads the config in use and builds the form from it: the agent
\* merges its patch over it (`plan_over`), the Settings save merges its patch over it the same way
\* (`settings_patch`, through `settings::merged`); AppState::remember reads the whole config and
\* changes its switch. SyncedConfig::merge_words merges the other computers' records into the ones
\* held and carries every other setting over.
Snap(o) ==
    /\ MayRun(o)
    /\ Step(o) = "snap"
    /\ content' = [content EXCEPT ![o] =
                     IF o \in FormSaves \cup Merges
                     THEN [form |-> [f \in Fields |-> IF f \in FieldsOf(o) THEN o ELSE mem.form[f]],
                           switch |-> mem.switch]
                     ELSE [form |-> mem.form, switch |-> TRUE]]
    /\ Advance(o)
    /\ UNCHANGED <<failed, mem, engine, book, path, tmp, inodes, nextInode, fd, lock,
                   lastField, lastSwitch>>

\* Store::write_words: writes a new file, reads it back and renames it over words.json. It is one
\* step here, because only a holder of the save lock takes it.
Words(o) ==
    /\ MayRun(o)
    /\ Step(o) = "words"
    /\ book' = content[o].form["words"]
    /\ Advance(o)
    /\ UNCHANGED <<failed, mem, engine, path, tmp, inodes, nextInode, fd, content, lock,
                   lastField, lastSwitch>>

\* write_private: `let _ = std::fs::remove_file(path)` on the shared temporary name.
RmTmp(o) ==
    /\ MayRun(o)
    /\ Step(o) = "rmtmp"
    /\ tmp' = 0
    /\ Advance(o)
    /\ UNCHANGED <<failed, mem, engine, book, path, inodes, nextInode, fd, content, lock,
                   lastField, lastSwitch>>

\* write_private: open with create_new; it fails if the name exists, and
\* write_atomically then removes the temporary name, whoever's it is.
Create(o) ==
    /\ MayRun(o)
    /\ Step(o) = "create"
    /\ IF tmp = 0
       THEN /\ tmp' = nextInode
            /\ inodes' = [inodes EXCEPT ![nextInode] = Empty]
            /\ fd' = [fd EXCEPT ![o] = nextInode]
            /\ nextInode' = nextInode + 1
            /\ Advance(o)
            /\ UNCHANGED <<failed, book, lock>>
       ELSE /\ tmp' = 0
            /\ Fail(o)
            /\ UNCHANGED <<pc, inodes, fd, nextInode>>
    /\ UNCHANGED <<mem, engine, path, content, lastField, lastSwitch>>

\* write_all through the open file: it reaches the inode wherever it is linked now.
Write(o) ==
    /\ MayRun(o)
    /\ Step(o) = "write"
    /\ inodes' = [inodes EXCEPT ![fd[o]] = content[o]]
    /\ Advance(o)
    /\ UNCHANGED <<failed, mem, engine, book, path, tmp, nextInode, fd, content, lock,
                   lastField, lastSwitch>>

\* std::fs::rename(&temporary, path): moves whatever the name holds now.
Rename(o) ==
    /\ MayRun(o)
    /\ Step(o) = "rename"
    /\ IF tmp # 0
       THEN /\ path' = tmp
            /\ tmp' = 0
            /\ Advance(o)
            /\ UNCHANGED <<failed, book, lock>>
       ELSE /\ Fail(o)
            /\ UNCHANGED <<pc, path, tmp>>
    /\ UNCHANGED <<mem, engine, inodes, nextInode, fd, content, lastField, lastSwitch>>

\* The disk refuses desktop.json after a form save wrote words.json, for example because it is full.
Refuse(o) ==
    /\ MayRun(o)
    /\ Step(o) = "rename" /\ o \in FormSaves
    /\ tmp' = 0
    /\ Fail(o)
    /\ UNCHANGED <<pc, mem, engine, path, inodes, nextInode, fd, content, lastField, lastSwitch>>

\* Store::replace: the item of a removed API key could not be deleted after the rename, so `write`
\* puts words.json (in Fail) and the config in use back and the save fails. A switch removes no key.
\* These writes are one step, because their writer still holds the lock.
PutBack(o) ==
    /\ MayRun(o)
    /\ o \in FormSaves
    /\ Step(o) \in {"apply", "unlock"} /\ Flow(o)[pc[o] - 1] \in {"rename", "write"}
    /\ inodes' = [inodes EXCEPT ![nextInode] = mem]
    /\ path' = nextInode
    /\ nextInode' = nextInode + 1
    /\ Fail(o)
    /\ UNCHANGED <<pc, mem, engine, tmp, fd, content, lastField, lastSwitch>>

\* AppState::apply (form saves and merges) or AppState::remember: `*config = ...` under its lock.
\* Resolving and sending the overlay style adds no file or config write and takes no save lock.
\* A save that gets here returns Ok.
Apply(o) ==
    /\ MayRun(o)
    /\ Step(o) = "apply"
    /\ mem' = content[o]
    /\ lastField' = [f \in Fields |-> IF o \notin SwitchFlips /\ f \in FieldsOf(o) THEN o ELSE lastField[f]]
    /\ lastSwitch' = IF o \in SwitchFlips THEN content[o].switch ELSE lastSwitch
    /\ Advance(o)
    /\ UNCHANGED <<failed, engine, book, path, tmp, inodes, nextInode, fd, content, lock>>

\* AppState::apply's `self.link.send(Control::Apply(..))`; the runner applies them in order.
Send(o) ==
    /\ MayRun(o)
    /\ Step(o) = "send"
    /\ engine' = content[o].form
    /\ Advance(o)
    /\ UNCHANGED <<failed, mem, book, path, tmp, inodes, nextInode, fd, content, lock,
                   lastField, lastSwitch>>

Quiet == \A o \in Ops : Finished(o)

Done == Quiet /\ UNCHANGED vars

Next ==
    \/ \E o \in Ops : Lock(o)
    \/ \E o \in Ops : Unlock(o)
    \/ \E o \in Ops : Snap(o)
    \/ \E o \in Ops : Words(o)
    \/ \E o \in Ops : RmTmp(o)
    \/ \E o \in Ops : Create(o)
    \/ \E o \in Ops : Write(o)
    \/ \E o \in Ops : Rename(o)
    \/ \E o \in Ops : Refuse(o)
    \/ \E o \in Ops : PutBack(o)
    \/ \E o \in Ops : Apply(o)
    \/ \E o \in Ops : Send(o)
    \/ Done

Spec == Init /\ [][Next]_vars

Values == Ops \cup {"f0", "empty", "none"}
Config == [form : [Fields -> Values], switch : BOOLEAN]

\* The shape of every variable; the chart command checks only this.
TypeOK ==
    /\ pc \in [Ops -> 1..11]
    /\ failed \in [Ops -> BOOLEAN]
    /\ mem \in Config
    /\ engine \in [Fields -> Values]
    /\ book \in Values
    /\ path \in 1..MaxInode
    /\ tmp \in 0..MaxInode
    /\ inodes \in [1..MaxInode -> Config]
    /\ nextInode \in 2..(MaxInode + 1)
    /\ fd \in [Ops -> 0..MaxInode]
    /\ content \in [Ops -> Config]
    /\ lock \in Ops \cup {"nobody"}
    /\ lastField \in [Fields -> FormSaves \cup Merges \cup {"f0"}]
    /\ lastSwitch \in BOOLEAN

\* What the next start reads: the lists from words.json and all else from desktop.json.
File == [inodes[path] EXCEPT !.form["words"] = book]

\* Store::save "replaces the file in one step": the file is always a whole save.
FileAlwaysWhole == \A f \in ConfigFields : File.form[f] \notin {"empty", "none"}

\* Once every save has returned, the running app, its engine and the two files agree.
RunningMatchesFile == Quiet => (File = mem /\ engine = mem.form)

\* Once every save has returned, each form field holds the value of the last reported save
\* that set it, so a save that sets one field never undoes another's; the switch holds the last
\* reported switch: a Save never writes the switch, a switch never writes the form
\* (decisions/app.md, "Packaged desktop with an OS-held login entry").
EachFieldKeepsItsLastSave ==
    Quiet => (\A f \in Fields : File.form[f] = lastField[f]) /\ File.switch = lastSwitch
================================================================================
