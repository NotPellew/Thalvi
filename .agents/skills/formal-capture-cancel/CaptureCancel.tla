---------------------------- MODULE CaptureCancel ----------------------------
EXTENDS Naturals, Sequences, TLC

CONSTANTS MaxControls, Scenario, DropCompletionGuard, ForgetEarlierStop, DropLockGuard
Commands == {"cancel", "pause", "resume", "toggle", "apply", "restart", "command", "quit"}
VARIABLES phase, queue, sent, off, quit, preEnds, ended, intentOff,
          stopRequested, cancelPending, cueDone, cueAccepted, closeDone,
          writing, cleaning, submit, result, delivered, starting, locked
vars == <<phase, queue, sent, off, quit, preEnds, ended, intentOff,
          stopRequested, cancelPending, cueDone, cueAccepted, closeDone,
          writing, cleaning, submit, result, delivered, starting, locked>>

NextOff(c, old) == CASE c = "pause" -> TRUE
                       [] c = "resume" -> FALSE
                       [] c = "toggle" -> ~old
                       [] OTHER -> old
Ends(c, old) == c \in {"cancel", "pause", "quit"}
                \/ (c = "toggle" /\ ~old)
Accumulate(old, ending) == IF ForgetEarlierStop THEN ending ELSE old \/ ending

Init == /\ phase = "pre"
        /\ queue = <<>> /\ sent = 0 /\ off = FALSE /\ quit = FALSE
        /\ preEnds = FALSE /\ ended = FALSE /\ intentOff = FALSE
        /\ stopRequested = FALSE /\ cancelPending = FALSE
        /\ cueDone = FALSE /\ cueAccepted = FALSE /\ closeDone = FALSE
        \* `cleaning` is opt-in dictation cleanup of a submit before its confirmation; a paste is
        \* cleaned after the ending instead, which this one stage stands for.
        \* It runs only when an explicit write does not.
        /\ writing \in BOOLEAN /\ cleaning \in BOOLEAN /\ (~writing \/ ~cleaning)
        \* `submit`: the capture ends with Enter, so its full text is shown and confirmed.
        /\ submit \in BOOLEAN
        /\ result = "none" /\ delivered = FALSE
        \* `starting`: Engine::start is connecting or waiting for the local model to load.
        /\ starting \in BOOLEAN
        \* `locked`: the screen was locked since the capture began. An unlock does not clear it.
        /\ locked = FALSE

\* A producer can enqueue between any two receives, including drain iterations.
\* Apply retunes after capture. A command start during another capture is discarded. Neither ends it.
Send(c) == /\ phase # "done" /\ sent < MaxControls
           /\ queue' = Append(queue, c) /\ sent' = sent + 1
           /\ intentOff' = NextOff(c, intentOff)
           /\ stopRequested' = (stopRequested \/ Ends(c, intentOff))
           /\ UNCHANGED <<phase, off, quit, preEnds, ended, cancelPending,
                          cueDone, cueAccepted, closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

\* One try_recv + Requests::take; the producer does not access Requests. Requests::take keeps
\* every ending decision in `ended`, which lasts through the whole drive call.
DrainOne == /\ phase \in {"pre", "finish"} /\ Len(queue) > 0
            /\ LET c == Head(queue) IN
               /\ off' = NextOff(c, off) /\ quit' = (quit \/ (c = "quit"))
               /\ preEnds' = IF phase = "pre"
                              THEN preEnds \/ Ends(c, off) ELSE preEnds
               /\ ended' = Accumulate(ended, Ends(c, off))
            /\ queue' = Tail(queue)
            /\ UNCHANGED <<phase, sent, intentOff, stopRequested, cancelPending,
                           cueDone, cueAccepted, closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

\* Engine::listen cuts and drains the previous capture's cue before this flow starts.
\* Its watch version is consumed at capture entry; this model covers only the new capture.
\* No control branch precedes the capture's first poll (biased select).
PreEmpty == /\ phase = "pre" /\ queue = <<>>
            /\ phase' = IF preEnds THEN "done" ELSE "active"
            /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                           stopRequested, cancelPending, cueDone, cueAccepted,
                           closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

\* The same pre-start drain admits a recording, which never loads a recognizer.
BeginAudio == /\ phase = "pre" /\ queue = <<>> /\ ~preEnds
              /\ ~starting /\ ~writing /\ ~cleaning /\ ~submit
              /\ phase' = "recording"
              /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                             stopRequested, cancelPending, cueDone, cueAccepted,
                             closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

\* Microphone frames, local preview events and the read-only T3 focus lookup stutter. Release,
\* cancellation, or failure returns directly to drive's final drain. A failure may carry "kept":
\* the clip recorded so far is copied to the clipboard, which the code gates on ~ended exactly
\* as it gates an accepted result.
AudioReturns(r) == /\ phase = "recording" /\ phase' = "finish"
                   /\ result' = IF cancelPending THEN "cancelled" ELSE r
                   /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                                  stopRequested, cancelPending, cueDone, cueAccepted,
                                  closeDone, writing, cleaning, submit, delivered, starting, locked>>

FaultPhases == {"fault_connect", "fault_frames", "fault_input_end", "fault_final"}

\* The engine is Pending here: capture, fault recovery, cleanup, the preview and review pause,
\* recognizer release or writing.
Receive == /\ phase \in ({"recording", "active", "cleaning", "ending", "preview", "confirm", "writing"} \cup FaultPhases)
           /\ ~quit /\ Len(queue) > 0
           /\ (~cancelPending \/ phase = "ending")
           /\ (Scenario = "all" \/ ~cueDone)
           /\ LET c == Head(queue) IN
              /\ off' = NextOff(c, off) /\ quit' = (quit \/ (c = "quit"))
              /\ cancelPending' = (cancelPending \/ Ends(c, off))
              /\ ended' = Accumulate(ended, Ends(c, off))
           /\ queue' = Tail(queue)
           /\ UNCHANGED <<phase, sent, preEnds, intentOff, stopRequested,
                          cueDone, cueAccepted, closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

\* Engine::start with a model still loading: the select polls cancellation first and has no time
\* limit, so this wait may last any number of steps. It ends when the model is ready, when the load
\* fails or reaches a download (a failed capture that delivers nothing), or by a cancel observed
\* first (ActiveCancelled).
\* Frames read during the wait, including after a hold is released, are not a step here: the cutoff
\* discards what follows the release, and that read neither admits delivery nor changes this wait.
Loaded == /\ phase = "active" /\ starting /\ ~cancelPending /\ starting' = FALSE
          /\ UNCHANGED <<phase, queue, sent, off, quit, preEnds, ended, intentOff,
                         stopRequested, cancelPending, cueDone, cueAccepted,
                         closeDone, writing, cleaning, submit, result, delivered, locked>>
LoadFailed == /\ phase = "active" /\ starting /\ ~cancelPending
              /\ phase' = "finish" /\ result' = "failed" /\ starting' = FALSE
              /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                             stopRequested, cancelPending, cueDone, cueAccepted,
                             closeDone, writing, cleaning, submit, delivered, locked>>

\* A submit with cleanup on is cleaned before its confirmation is shown. The confirmation is the
\* ending pause, so this await is before Accept. A cancel here yields a cancelled result and
\* delivers nothing.
Prepare == /\ phase = "active" /\ ~starting /\ ~cancelPending /\ cleaning /\ submit
           /\ phase' = "cleaning"
           /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                          stopRequested, cancelPending, cueDone, cueAccepted,
                          closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

\* Dictation cleanup. Writer::clean polls cancellation first; a cancel pastes nothing.
CleanupReturns == /\ phase = "cleaning"
                  /\ phase' = IF cancelPending THEN "finish" ELSE "active"
                  /\ result' = IF cancelPending THEN "cancelled" ELSE "none"
                  /\ cleaning' = FALSE
                  /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                                 stopRequested, cancelPending, cueDone, cueAccepted,
                                 closeDone, writing, submit, delivered, starting, locked>>

\* A live Submit shows its preview before acceptance, including after an upload final.
ShowSubmit == /\ phase = "active" /\ ~starting /\ ~cancelPending /\ ~cleaning /\ submit
              /\ phase' = "preview"
              /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                             stopRequested, cancelPending, cueDone, cueAccepted,
                             closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

\* For other routes, any pre-accept awaits, including a Task's quiet pause,
\* stay in "active". Observed cancellation cannot accept.
Accept == /\ phase = "active" /\ ~starting /\ ~cancelPending /\ ~cleaning /\ ~submit /\ phase' = "ending"
          /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                         stopRequested, cancelPending, cueDone, cueAccepted,
                         closeDone, writing, cleaning, submit, result, delivered, starting, locked>>
\* A known fault retires ending actions before replaying queued speech. The abstract active
\* phase also represents an already released capture, which skips frames and input end.
AudioFault(inputEnded) ==
    /\ phase \in {"active", "cleaning", "preview", "confirm"} /\ ~cancelPending
    /\ phase' = IF starting THEN "fault_connect"
                ELSE IF inputEnded THEN "fault_final" ELSE "fault_frames"
    /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                   stopRequested, cancelPending, cueDone, cueAccepted,
                   closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

\* Engine::start keeps polling connection under the ready deadline after an interruption.
FaultConnected ==
    /\ phase = "fault_connect" /\ ~cancelPending
    /\ phase' = "fault_frames" /\ starting' = FALSE
    /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                   stopRequested, cancelPending, cueDone, cueAccepted,
                   closeDone, writing, cleaning, submit, result, delivered, locked>>

\* Sending queued audio and ending input are distinct cancellation-first waits.
FaultAudioSent ==
    /\ phase = "fault_frames" /\ ~cancelPending
    /\ phase' = "fault_input_end"
    /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                   stopRequested, cancelPending, cueDone, cueAccepted,
                   closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

FaultInputEnded ==
    /\ phase = "fault_input_end" /\ ~cancelPending
    /\ phase' = "fault_final"
    /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                   stopRequested, cancelPending, cueDone, cueAccepted,
                   closeDone, writing, cleaning, submit, result, delivered, starting, locked>>

\* A cancel wins each wait. Connection/recognizer errors, silence, or the end of the final
\* wait keep a failed outcome. Neither outcome admits delivery.
FaultReturns ==
    /\ phase \in FaultPhases
    /\ phase' = "finish"
    /\ result' = IF cancelPending THEN "cancelled" ELSE "failed"
    /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                   stopRequested, cancelPending, cueDone, cueAccepted,
                   closeDone, writing, cleaning, submit, delivered, starting, locked>>

\* The desktop may report a lock at any step, from a thread of its own.
ScreenLocks == /\ phase # "done" /\ ~locked /\ locked' = TRUE
               /\ UNCHANGED <<phase, queue, sent, off, quit, preEnds, ended, intentOff,
                              stopRequested, cancelPending, cueDone, cueAccepted, closeDone,
                              writing, cleaning, submit, result, delivered, starting>>

\* Before acceptance the locked frame source fails, which is an AudioFault. Engine::conclude_unlocked
\* cuts the recognizer's release and Finishing::finish the writing, as a cancel does; the outcome is
\* then a failure that keeps the words.
LockStops == /\ phase \in {"ending", "writing"} /\ locked /\ ~cancelPending
             /\ cancelPending' = TRUE
             /\ UNCHANGED <<phase, queue, sent, off, quit, preEnds, ended, intentOff,
                            stopRequested, cueDone, cueAccepted, closeDone,
                            writing, cleaning, submit, result, delivered, starting, locked>>

\* Every end without an accept (cancel, failure, "never mind") delivers nothing.
ActiveCancelled == /\ phase = "active" /\ cancelPending
                   /\ phase' = "finish" /\ result' = "cancelled"
                   /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                                  stopRequested, cancelPending, cueDone, cueAccepted,
                                  closeDone, writing, cleaning, submit, delivered, starting, locked>>

\* The accepted cue runs independently: its completion or cancellation only records feedback.
\* It may end while close, later processing or delivery admission has already finished.
CueReturns == /\ (phase = "ending" \/ closeDone) /\ ~cueDone
              /\ cueDone' = TRUE /\ cueAccepted' = ~cancelPending
              /\ UNCHANGED <<phase, queue, sent, off, quit, preEnds, ended, intentOff,
                             stopRequested, cancelPending, closeDone, writing, cleaning,
                             submit, result, delivered, starting, locked>>

\* Accepted end_with awaits only recognizer release, polling cancellation first.
\* The runner's completion drain still guards admission when release returns Accepted.
CloseReturns == /\ phase = "ending" /\ ~closeDone
                /\ closeDone' = TRUE
                /\ phase' = IF ~cancelPending /\ writing THEN "writing" ELSE "finish"
                /\ result' = IF ~cancelPending /\ writing THEN "none"
                              ELSE IF cancelPending THEN "cancelled" ELSE "accepted"
                /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                               stopRequested, cancelPending, cueDone, cueAccepted,
                               writing, cleaning, submit, delivered, starting, locked>>

\* The renderer must report the full text was presented before the review interval starts.
PreviewReturns(shown) == /\ phase = "preview"
                         /\ phase' = IF cancelPending \/ ~shown THEN "finish" ELSE "confirm"
                         /\ result' = IF cancelPending THEN "cancelled"
                                       ELSE IF shown THEN "none" ELSE "failed"
                         /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                                        stopRequested, cancelPending, cueDone, cueAccepted,
                                        closeDone, writing, cleaning, submit, delivered, starting, locked>>

ConfirmReturns(stillShown) ==
    /\ phase = "confirm"
    /\ phase' = IF cancelPending \/ ~stillShown THEN "finish" ELSE "ending"
    /\ result' = IF cancelPending THEN "cancelled"
                  ELSE IF stillShown THEN "none" ELSE "failed"
    /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                   stopRequested, cancelPending, cueDone, cueAccepted,
                   closeDone, writing, cleaning, submit, delivered, starting, locked>>

\* An explicit write, in Finishing::finish: the same drive call awaits it right after the capture, and a
\* cancel reaches it through a watch of its own, which cancelPending stands for as well.
\* It never continues into dictation cleanup: cleanup is the other path.
WritingReturns == /\ phase = "writing" /\ phase' = "finish"
                  /\ result' = IF cancelPending THEN "cancelled" ELSE "accepted"
                  /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                                 stopRequested, cancelPending, cueDone, cueAccepted,
                                 closeDone, writing, cleaning, submit, delivered, starting, locked>>

\* Last empty try_recv is the admission fence; later sends belong to the next flow. Settling
\* delivers an outcome only if no ending control was consumed anywhere in drive and the screen was
\* not locked meanwhile. A recording the lock stopped is copied after the unlock, a later flow.
FinishEmpty == /\ phase = "finish" /\ queue = <<>> /\ phase' = "done"
               /\ delivered' = (result \in {"accepted", "kept"}
                                /\ (DropCompletionGuard \/ ~ended)
                                /\ (DropLockGuard \/ ~locked))
               /\ UNCHANGED <<queue, sent, off, quit, preEnds, ended, intentOff,
                              stopRequested, cancelPending, cueDone, cueAccepted,
                              closeDone, writing, cleaning, submit, result, starting, locked>>

Next == (\E c \in Commands : Send(c)) \/ DrainOne \/ PreEmpty \/ BeginAudio \/ Receive
        \/ (\E r \in {"accepted", "kept", "failed"} : AudioReturns(r))
        \/ Loaded \/ LoadFailed \/ Prepare \/ CleanupReturns \/ ShowSubmit \/ Accept \/ ActiveCancelled
        \/ FaultConnected \/ FaultAudioSent \/ FaultInputEnded \/ FaultReturns \/ CueReturns \/ CloseReturns
        \/ WritingReturns \/ FinishEmpty \/ ScreenLocks \/ LockStops
        \/ (\E shown \in BOOLEAN : PreviewReturns(shown) \/ ConfirmReturns(shown) \/ AudioFault(shown))
Spec == Init /\ [][Next]_vars
\* The shape of every variable; the chart command checks only this.
TypeOK == /\ phase \in ({"pre", "recording", "active", "cleaning", "ending", "preview", "confirm", "writing", "finish", "done"} \cup FaultPhases)
          /\ queue \in Seq(Commands) /\ Len(queue) <= MaxControls /\ sent \in 0..MaxControls
          /\ \A b \in {off, quit, preEnds, ended, intentOff, stopRequested, cancelPending, cueDone,
                       cueAccepted, closeDone, writing, cleaning, submit, delivered, starting, locked} : b \in BOOLEAN
          /\ result \in {"none", "failed", "cancelled", "accepted", "kept"}
NoDeliveryAfterStop == delivered => ~stopRequested
NoDeliveryAfterLock == delivered => ~locked
\* Nothing is accepted while the model is still loading.
AcceptedOnlyAfterLoad == phase \in {"cleaning", "ending", "preview", "confirm", "writing"} => ~starting
=============================================================================
