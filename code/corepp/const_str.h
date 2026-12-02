/*
===========================================================================
Copyright (C) 2015 the OpenMoHAA team

This file is part of OpenMoHAA source code.

OpenMoHAA source code is free software; you can redistribute it
and/or modify it under the terms of the GNU General Public License as
published by the Free Software Foundation; either version 2 of the License,
or (at your option) any later version.

OpenMoHAA source code is distributed in the hope that it will be
useful, but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with OpenMoHAA source code; if not, write to the Free Software
Foundation, Inc., 51 Franklin St, Fifth Floor, Boston, MA  02110-1301  USA
===========================================================================
*/

// const_str.h: Strings constant, improve performance in string comparison

#pragma once

typedef unsigned int const_str;

#ifdef GAME_DLL

#define MOHAA_BUILTIN_STRINGS(X) \
    X(STRING_EMPTY, "") \
    X(STRING_TOUCH, "touch") \
    X(STRING_BLOCK, "block") \
    X(STRING_TRIGGER, "trigger") \
    X(STRING_USE, "use") \
    X(STRING_DAMAGE, "damage") \
    X(STRING_LOCATION, "location") \
    X(STRING_SAY, "say") \
    X(STRING_FAIL, "fail") \
    X(STRING_BUMP, "bump") \
    X(STRING_DEFAULT, "default") \
    X(STRING_ALL, "all") \
    X(STRING_MOVE_ACTION, "move_action") \
    X(STRING_RESUME, "resume") \
    X(STRING_OPEN, "open") \
    X(STRING_CLOSE, "close") \
    X(STRING_PICKUP, "pickup") \
    X(STRING_REACH, "reach") \
    X(STRING_START, "start") \
    X(STRING_TELEPORT, "teleport") \
    X(STRING_MOVE, "move") \
    X(STRING_MOVE_END, "move_end") \
    X(STRING_MOVETO, "moveto") \
    X(STRING_WALKTO, "walkto") \
    X(STRING_RUNTO, "runto") \
    X(STRING_CROUCHTO, "crouchto") \
    X(STRING_CRAWLTO, "crawlto") \
    X(STRING_STOP, "stop") \
    X(STRING_RESET, "reset") \
    X(STRING_PRESPAWN, "prespawn") \
    X(STRING_SPAWN, "spawn") \
    X(STRING_PLAYERSPAWN, "playerspawn") \
    X(STRING_SKIP, "skip") \
    X(STRING_ROUNDSTART, "roundstart") \
    X(STRING_VISIBLE, "visible") \
    X(STRING_NOT_VISIBLE, "not_visible") \
    X(STRING_DONE, "done") \
    X(STRING_ANIMDONE, "animdone") \
    X(STRING_UPPERANIMDONE, "upperanimdone") \
    X(STRING_SAYDONE, "saydone") \
    X(STRING_FLAGGEDANIMDONE, "flaggedanimdone") \
    X(STRING_IDLE, "idle") \
    X(STRING_WALK, "walk") \
    X(STRING_SHUFFLE, "shuffle") \
    X(STRING_ANIM_CROUCH_SCR, "anim/crouch.scr") \
    X(STRING_FORGOT, "forgot") \
    X(STRING_JOG_HUNCH, "jog_hunch") \
    X(STRING_JOG_HUNCH_RIFLE, "jog_hunch_rifle") \
    X(STRING_KILLED, "killed") \
    X(STRING_ALARM, "alarm") \
    X(STRING_SCRIPTCLASS, "scriptclass") \
    X(STRING_FACT_SCRIPT_FACTORY, "ai/utils/fact_script_factory.scr") \
    X(STRING_DEATH, "death") \
    X(STRING_DEATH_FALL_TO_KNEES, "death_fall_to_knees") \
    X(STRING_ENEMY, "enemy") \
    X(STRING_DEAD, "dead") \
    X(STRING_MOOD, "mood") \
    X(STRING_PATROL, "patrol") \
    X(STRING_RUNNER, "runner") \
    X(STRING_FOLLOW, "follow") \
    X(STRING_ACTION, "action") \
    X(STRING_MOVE_BEGIN, "move_begin") \
    X(STRING_ACTION_BEGIN, "action_begin") \
    X(STRING_ACTION_END, "action_end") \
    X(STRING_SUCCESS, "success") \
    X(STRING_ENTRY, "entry") \
    X(STRING_EXIT, "exit") \
    X(STRING_PATH, "path") \
    X(STRING_NODE, "node") \
    X(STRING_ASK_COUNT, "ask_count") \
    X(STRING_ATTACKER, "attacker") \
    X(STRING_USECOVER, "usecover") \
    X(STRING_WAITCOVER, "waitcover") \
    X(STRING_VOID, "void") \
    X(STRING_END, "end") \
    X(STRING_ATTACK, "attack") \
    X(STRING_NEAR, "near") \
    X(STRING_PAPERS, "papers") \
    X(STRING_CHECK_PAPERS, "check_papers") \
    X(STRING_TIMEOUT, "timeout") \
    X(STRING_HOSTILE, "hostile") \
    X(STRING_LEADER, "leader") \
    X(STRING_GAMEMAP, "gamemap") \
    X(STRING_BORED, "bored") \
    X(STRING_NERVOUS, "nervous") \
    X(STRING_CURIOUS, "curious") \
    X(STRING_ALERT, "alert") \
    X(STRING_GREET, "greet") \
    X(STRING_DEFEND, "depend") \
    X(STRING_ANIM, "anim") \
    X(STRING_ANIM_SCRIPTED, "anim_scripted") \
    X(STRING_ANIM_CURIOUS, "anim_curious") \
    X(STRING_ANIMLOOP, "animloop") \
    X(STRING_UNDEFINED, "undefined") \
    X(STRING_NOTSET, "notset") \
    X(STRING_INCREMENT, "increment") \
    X(STRING_DECREMENT, "decrement") \
    X(STRING_TOGGLE, "toggle") \
    X(STRING_NORMAL, "normal") \
    X(STRING_SUSPENSE, "suspend") \
    X(STRING_MYSTERY, "mystery") \
    X(STRING_SURPRISE, "surprise") \
    X(STRING_ANIM_CROUCH_RUN_SCR, "anim/crouch_run.scr") \
    X(STRING_ANIM_AIM_SCR, "anim/aim.scr") \
    X(STRING_ANIM_SHOOT_SCR, "anim/shoot.scr") \
    X(STRING_ANIM_MG42_SHOOT_SCR, "anim/mg42_shoot.scr") \
    X(STRING_ANIM_MG42_IDLE_SCR, "anim/mg42_idle.scr") \
    X(STRING_ANIM_MG42_RELOAD_SCR, "anim/mg42_reload.scr") \
    X(STRING_DRIVE, "drive") \
    X(STRING_GLOBAL_WEAPON_SCR, "global/weapon.scr") \
    X(STRING_GLOBAL_MOVETO_SCR, "global/moveto.scr") \
    X(STRING_GLOBAL_ANIM_SCR, "global/anim.scr") \
    X(STRING_GLOBAL_ANIM_SCRIPTED_SCR, "global/anim_scripted.scr") \
    X(STRING_GLOBAL_ANIM_NOCLIP_SCR, "global/anim_noclip.scr") \
    X(STRING_GLOBAL_ANIM_ATTACHED_SCR, "global/anim_attached.scr") \
    X(STRING_GLOBAL_WALKTO_SCR, "global/walkto.scr") \
    X(STRING_GLOBAL_RUNTO_SCR, "global/runto.scr") \
    X(STRING_AIMAT, "aimat") \
    X(STRING_GLOBAL_DISABLE_AI_SCR, "global/disabled_ai.scr") \
    X(STRING_GLOBAL_CROUCHTO_SCR, "global/crouchto.scr") \
    X(STRING_GLOBAL_CRAWLTO_SCR, "global/crawlto.scr") \
    X(STRING_GLOBAL_KILLED_SCR, "global/killed.scr") \
    X(STRING_GLOBAL_PAIN_SCR, "global/pain.scr") \
    X(STRING_PAIN, "pain") \
    X(STRING_TRACK, "track") \
    X(STRING_HASENEMY, "hasenemy") \
    X(STRING_ANIM_COWER_SCR, "anim/cower.scr") \
    X(STRING_ANIM_STAND_SCR, "anim/stand.scr") \
    X(STRING_ANIM_IDLE_SCR, "anim/idle.scr") \
    X(STRING_ANIM_SURPRISE_SCR, "anim/surprise.scr") \
    X(STRING_ANIM_STANDSHOCK_SCR, "anim/standshock.scr") \
    X(STRING_ANIM_STANDIDENTIFY_SCR, "anim/standidentify.scr") \
    X(STRING_ANIM_STANDFLINCH_SCR, "anim/standflinch.scr") \
    X(STRING_ANIM_DOG_IDLE_SCR, "anim/dog_idle.scr") \
    X(STRING_ANIM_DOG_ATTACK_SCR, "anim/dog_attack.scr") \
    X(STRING_ANIM_DOG_CURIOUS_SCR, "anim/dog_curious.scr") \
    X(STRING_ANIM_DOG_CHASE_SCR, "anim/dog_chase.scr") \
    X(STRING_CANNON, "cannon") \
    X(STRING_GRENADE, "grenade") \
    X(STRING_BADPLACE, "badplace") \
    X(STRING_HEAVY, "heavy") \
    X(STRING_ITEM, "item") \
    X(STRING_ITEMS, "items") \
    X(STRING_ITEM1, "item1") \
    X(STRING_ITEM2, "item2") \
    X(STRING_ITEM3, "item3") \
    X(STRING_ITEM4, "item4") \
    X(STRING_STAND, "stand") \
    X(STRING_MG, "mg") \
    X(STRING_PISTOL, "pistol") \
    X(STRING_RIFLE, "rifle") \
    X(STRING_SMG, "smg") \
    X(STRING_TURNTO, "turnto") \
    X(STRING_STANDING, "standing") \
    X(STRING_CROUCHING, "crouching") \
    X(STRING_PRONE, "prone") \
    X(STRING_OFFGROUND, "offground") \
    X(STRING_WALKING, "walking") \
    X(STRING_RUNNING, "running") \
    X(STRING_FALLING, "falling") \
    X(STRING_ANIM_NOTHING, "anim_nothing") \
    X(STRING_ANIM_DIRECT, "anim_direct") \
    X(STRING_ANIM_PATH, "anim_path") \
    X(STRING_ANIM_WAYPOINT, "anim_waypoint") \
    X(STRING_ANIM_DIRECT_NOGRAVITY, "anim_direct_nogravity") \
    X(STRING_EMOTION_NONE, "emotion_none") \
    X(STRING_EMOTION_NEUTRAL, "emotion_neutral") \
    X(STRING_EMOTION_WORRY, "emotion_worry") \
    X(STRING_EMOTION_PANIC, "emotion_panic") \
    X(STRING_EMOTION_FEAR, "emotion_fear") \
    X(STRING_EMOTION_DISGUST, "emotion_disgust") \
    X(STRING_EMOTION_ANGER, "emotion_anger") \
    X(STRING_EMOTION_AIMING, "emotion_aiming") \
    X(STRING_EMOTION_DETERMINED, "emotion_determined") \
    X(STRING_EMOTION_DEAD, "emotion_dead") \
    X(STRING_EMOTION_CURIOUS, "emotion_curious") \
    X(STRING_ANIM_EMOTION_SCR, "anim/emotion.scr") \
    X(STRING_FORCEANIM, "forceanim") \
    X(STRING_FORCEANIM_SCRIPTED, "forceanim_scripted") \
    X(STRING_TURRET, "turret") \
    X(STRING_COVER, "cover") \
    X(STRING_ANIM_PAIN_SCR, "anim/pain.scr") \
    X(STRING_ANIM_KILLED_SCR, "anim/killed.scr") \
    X(STRING_ANIM_ATTACK_SCR, "anim/attack.scr") \
    X(STRING_ANIM_SNIPER_SCR, "anim/sniper.scr") \
    X(STRING_ANIM_SUPPRESS_SCR, "anim/suppress.scr") \
    X(STRING_KNEES, "knees") \
    X(STRING_CRAWL, "crawl") \
    X(STRING_FLOOR, "floor") \
    X(STRING_ANIM_PATROL_SCR, "anim/patrol.scr") \
    X(STRING_ANIM_RUN_SCR, "anim/run.scr") \
    X(STRING_CROUCH, "crouch") \
    X(STRING_CROUCHWALK, "crouchwalk") \
    X(STRING_CROUCHRUN, "crouchrun") \
    X(STRING_ANIM_CROUCH_WALK_SCR, "anim/crouch_walk.scr") \
    X(STRING_ANIM_WALK_SCR, "anim/walk.scr") \
    X(STRING_ANIM_PRONE_SCR, "anim/prone.scr") \
    X(STRING_ANIM_RUNAWAYFIRING_SCR, "anim/runawayfiring.scr") \
    X(STRING_ANIM_RUN_SHOOT_SCR, "anim/run_shoot.scr") \
    X(STRING_ANIM_RUNTO_ALARM_SCR, "anim/runto_alarm.scr") \
    X(STRING_ANIM_RUNTO_CASUAL_SCR, "anim/runto_casual.scr") \
    X(STRING_ANIM_RUNTO_COVER_SCR, "anim/runto_cover.scr") \
    X(STRING_ANIM_RUNTO_DANGER_SCR, "anim/runto_danger.scr") \
    X(STRING_ANIM_RUNTO_DIVE_SCR, "anim/runto_dive.scr") \
    X(STRING_ANIM_RUNTO_FLEE_SCR, "anim/runto_flee.scr") \
    X(STRING_ANIM_RUNTO_INOPEN_SCR, "anim/runto_inopen.scr") \
    X(STRING_ANIM_DISGUISE_SALUTE_SCR, "anim/disguise_salute.scr") \
    X(STRING_ANIM_DISGUISE_WAIT_SCR, "anim/disguise_wait.scr") \
    X(STRING_ANIM_DISGUISE_PAPERS_SCR, "anim/disguise_papers.scr") \
    X(STRING_ANIM_DISGUISE_ENEMY_SCR, "anim/disguise_enemy.scr") \
    X(STRING_ANIM_DISGUISE_HALT_SCR, "anim/disguise_halt.scr") \
    X(STRING_ANIM_DISGUISE_ACCEPT_SCR, "anim/disguise_accept.scr") \
    X(STRING_ANIM_DISGUISE_DENY_SCR, "anim/disguise_deny.scr") \
    X(STRING_ANIM_CORNERLEFT_SCR, "anim/cornerleft.scr") \
    X(STRING_ANIM_CORNERRIGHT_SCR, "anim/cornerright.scr") \
    X(STRING_ANIM_OVERATTACK_SCR, "anim/overattack.scr") \
    X(STRING_ANIM_LOWWALL_SCR, "anim/lowwall.scr") \
    X(STRING_ANIM_HIGHWALL_SCR, "anim/highwall.scr") \
    X(STRING_ANIM_CONTINUE_LAST_ANIM_SCR, "anim/continue_last_anim.scr") \
    X(STRING_FLAGGED, "flagged") \
    X(STRING_ANIM_FULLBODY_SCR, "anim/fullbody.scr") \
    X(STRING_DISGUISE_SALUTE, "salute") \
    X(STRING_DISGUISE_SENTRY, "sentry") \
    X(STRING_DISGUISE_OFFICER, "officer") \
    X(STRING_DISGUISE_ROVER, "rover") \
    X(STRING_DISGUISE_NONE, "none") \
    X(STRING_MACHINEGUNNER, "machinegunner") \
    X(STRING_DISGUISE, "disguise") \
    X(STRING_DOG_IDLE, "dog_idle") \
    X(STRING_DOG_ATTACK, "dog_attack") \
    X(STRING_DOG_CURIOUS, "dog_curious") \
    X(STRING_DOG_GRENADE, "dog_grenade") \
    X(STRING_ANIM_GRENADERETURN_SCR, "anim/grenadeturn.scr") \
    X(STRING_ANIM_GRENADEKICK_SCR, "anim/grenadekick.scr") \
    X(STRING_ANIM_GRENADETHROW_SCR, "anim/grenadethrow.scr") \
    X(STRING_ANIM_GRENADETOSS_SCR, "anim/grenadetoss.scr") \
    X(STRING_ANIM_GRENADEMARTYR_SCR, "anim/grenademartyr.scr") \
    X(STRING_MOVEDONE, "movedone") \
    X(STRING_AIM, "aim") \
    X(STRING_ONTARGET, "ontarget") \
    X(STRING_UNARMED, "unarmed") \
    X(STRING_BALCONY_IDLE, "balcony_idle") \
    X(STRING_BALCONY_CURIOUS, "balcony_curious") \
    X(STRING_BALCONY_ATTACK, "balcony_attack") \
    X(STRING_BALCONY_DISGUISE, "balcony_disguise") \
    X(STRING_BALCONY_GRENADE, "balcony_grenade") \
    X(STRING_BALCONY_PAIN, "balcony_pain") \
    X(STRING_BALCONY_KILLED, "balcony_killed") \
    X(STRING_WEAPONLESS, "weaponless") \
    X(STRING_DEATH_BALCONY_INTRO, "death_balcony_intro") \
    X(STRING_DEATH_BALCONY_LOOP, "death_balcony_loop") \
    X(STRING_DEATH_BALCONY_OUTTRO, "death_balcony_outtro") \
    X(STRING_SOUNDDONE, "sounddone") \
    X(STRING_NOCLIP, "noclip") \
    X(STRING_GERMAN, "german") \
    X(STRING_AMERICAN, "american") \
    X(STRING_SPECTATOR, "spectator") \
    X(STRING_FREEFORALL, "freeforall") \
    X(STRING_ALLIES, "allies") \
    X(STRING_AXIS, "axis") \
    X(STRING_DRAW, "draw") \
    X(STRING_KILLS, "kills") \
    X(STRING_ALLIESWIN, "allieswin") \
    X(STRING_AXISWIN, "axiswin") \
    X(STRING_ANIM_SAY_CURIOUS_SIGHT_SCR, "anim/say_curious_sight.scr") \
    X(STRING_ANIM_SAY_CURIOUS_SOUND_SCR, "anim/say_curious_sound.scr") \
    X(STRING_ANIM_SAY_GRENADE_SIGHTED_SCR, "anim/say_grenade_sighted.scr") \
    X(STRING_ANIM_SAY_KILL_SCR, "anim/say_kill.scr") \
    X(STRING_ANIM_SAY_MANDOWN_SCR, "anim/say_mandown.scr") \
    X(STRING_ANIM_SAY_SIGHTED_SCR, "anim/say_sighted.scr") \
    X(STRING_VEHICLEANIMDONE, "vehicleanimdone") \
    X(STRING_POSTTHINK, "postthink") \
    X(STRING_TURNDONE, "turndone") \
    X(STRING_ANIM_NO_KILLED_SCR, "anim/no_anim_killed.scr") \
    X(STRING_MG42, "mg42") \
    X(STRING_MP40, "mp40") \
    /* Added in 2.0 */ \
    X(STRING_AUTO, "auto") \
    X(STRING_BOTH, "both") \
    /* Added in 2.30 */ \
    X(STRING_RUNANDSHOOT, "runandshoot") \
    /* Added in OPM */ \
    X(STRING_RESPAWN, "respawn") \
    X(STRING_VIEWMODELANIM_DONE, "viewmodelanim_done")

enum {
    STRING_NULL = 0,
#define MOHAA_STRING_ID(id, spelling) id,
    MOHAA_BUILTIN_STRINGS(MOHAA_STRING_ID)
#undef MOHAA_STRING_ID
    STRING_LENGTH_
};
static_assert(STRING_EMPTY == 1, "Archive string IDs start at one");

#else

enum {
    STRING_NULL  = 0,
    STRING_EMPTY = 1
};

#endif
