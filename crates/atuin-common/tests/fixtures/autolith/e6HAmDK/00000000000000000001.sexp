(:CONVERSATION :VERSION 2 :ID #1="e6HAmDK" :CREATED-AT 4006818143 :DIRECTORY
 #A((11) BASE-CHAR . "/home/user/") :PROMPT-CACHE-KEY #1# :TITLE NIL
 :TITLE-SOURCE NIL :MODEL "deepseek-v4.1-flash-1214" :MODEL-PROVIDER
 "refuseless" :REASONING-EFFORT "low" :CHUNK-START-SEQUENCE 1
 :IMAGE-ARTIFACT-MANIFEST (:COMPLETE-P T :NAMES NIL) :WORKING-SECONDS 0
 :USER-TURN-COUNT 0 :LAST-ACTIVITY-AT NIL :PICKER-SEARCH-MESSAGE-COUNT 0
 :PICKER-PREVIEW NIL :PENDING-INPUT-IDENTIFIERS NIL :USER-OPERATION-RECORDS NIL
 :INPUT-HISTORY-LAST-SEQUENCE 0 :PROMPT-CACHE-USAGE NIL :USAGE-TOTALS
 (0 0 0 0 0 NIL) :PENDING-ASYNC-LISP-EVENTS NIL :LATEST-GOAL-RECORD NIL)
(:CONFIGURATION :SEQ 1 :TIME 4006818194 :MODEL "deepseek-v4.1-flash-1214"
 :MODEL-PROVIDER "refuseless" :REASONING-EFFORT "low")
(:MESSAGE :SEQ 2 :TIME 4006818194 :ROLE :USER :CONTENT "hello" :SUBMISSION
 (:ID "077a5159-04bd-4c47-a804-19cec2238585" :SOURCE :STEERING)
 :PENDING-INPUT-IDENTIFIER "channel:b37070d1-2ead-4dad-aaa2-469ab98a0f11"
 :WIRE-JSON
 "{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"hello\"}]}")
(:PROVIDER-ITEM :SEQ 3 :TIME 4006818199 :WIRE-JSON
 "{\"type\":\"reasoning_content\",\"content\":\"The user says \\\"hello\\\".\"}"
 :TOOL-LABEL NIL)
(:PROVIDER-ITEM :SEQ 4 :TIME 4006818199 :WIRE-JSON
 "{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello! What do you need?\"}]}"
 :TOOL-LABEL NIL)
(:PROVIDER :SEQ 5 :TIME 4006818199 :METADATA
 (:REQUEST-NUMBER 1 :RESPONSE-ID "chatcmpl-e152e2d460c0" :USAGE
  (("completion_tokens" 454)
   ("completion_tokens_details" (("reasoning_tokens" 429)))
   ("input_tokens" 25019) ("output_tokens" 454) ("prompt_tokens" 25019)
   ("total_tokens" 25473))
  :REQUEST-IDENTITY (:REFUSELESS "deepseek-v4.1-flash-1214") :ANNEALING-TURN-P
  T))
