/*
===========================================================================
Copyright (C) 2025 the OpenMoHAA team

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

// gamescript.cpp : Subclass of script that preprocesses labels

#include "glb_local.h"
#include "gamescript.h"
#include <algorithm>
#include <atomic>
#include <cerrno>
#include <climits>
#include <cstddef>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <unordered_map>
#include "scriptcompiler.h"
#include "scriptmaster.h"
#include "scriptthread.h"
#include "scriptclass.h"
#include "scriptexception.h"
#include "game.h"
#include "level.h"
#include "parm.h"
#include "../corepp/short3.h"

#if defined(__aarch64__) && defined(__ARM_FEATURE_CRC32) && defined(__BYTE_ORDER__) \
    && (__BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__)
#    include <arm_acle.h>
#    define SCB_USE_ARM_CRC32 1
#else
#    define SCB_USE_ARM_CRC32 0
#endif

#ifdef _WIN32
#    include <direct.h>
#    include <io.h>
#    include <process.h>
#    include <sys/stat.h>
#else
#    include <dirent.h>
#    include <fcntl.h>
#    include <sys/stat.h>
#    include <unistd.h>
#endif

static unsigned char *current_progBuffer = NULL;

str& AbstractScript::Filename(void)
{
    return Director.GetString(m_Filename);
}

const_str AbstractScript::ConstFilename(void)
{
    return m_Filename;
}

void AbstractScript::ResetLineOffsets()
{
    m_LineOffsets.clear();
    m_LineOffsetsBuffer = NULL;
    m_LineOffsetsLength = 0;
    m_SourceScanLen     = 0;
    m_LastLineIdx       = 0;
}

void AbstractScript::EnsureLineOffsets()
{
    if (m_LineOffsetsBuffer == m_SourceBuffer && m_LineOffsetsLength == m_SourceLength
        && !m_LineOffsets.empty()) {
        return;
    }

    m_LineOffsets.clear();
    m_LineOffsets.push_back(0);
    m_LastLineIdx = 0;

    const char *nul = static_cast<const char *>(memchr(m_SourceBuffer, '\0', m_SourceLength));
    m_SourceScanLen = nul ? static_cast<size_t>(nul - m_SourceBuffer) : m_SourceLength;

    m_LineOffsets.reserve(m_SourceScanLen / 32 + 16);

    const char *cur = m_SourceBuffer;
    const char *end = m_SourceBuffer + m_SourceScanLen;
    while (cur < end) {
        const char *nl = static_cast<const char *>(memchr(cur, '\n', static_cast<size_t>(end - cur)));
        if (!nl) {
            break;
        }
        m_LineOffsets.push_back(static_cast<uint32_t>((nl - m_SourceBuffer) + 1));
        cur = nl + 1;
    }

    m_LineOffsetsBuffer = m_SourceBuffer;
    m_LineOffsetsLength = m_SourceLength;
}

bool AbstractScript::EnsureSourceBuffer()
{
    if (m_SourceBuffer) {
        return true;
    }

    if (m_bLazySourceAttempted || m_Filename == STRING_NULL) {
        return false;
    }

    m_bLazySourceAttempted = true;

    const str& filename = Filename();
    if (!filename.length()) {
        return false;
    }

    void      *rawBuffer = NULL;
    const long rawLength = gi.FS_ReadFile(filename.c_str(), &rawBuffer, qtrue);
    if (rawLength < 0 || !rawBuffer) {
        if (rawBuffer) {
            gi.FS_FreeFile(rawBuffer);
        }
        return false;
    }

    const size_t len = static_cast<size_t>(rawLength);
    m_SourceBuffer   = static_cast<char *>(gi.Malloc(len + 2));
    if (!m_SourceBuffer) {
        gi.FS_FreeFile(rawBuffer);
        return false;
    }

    if (len > 0) {
        memcpy(m_SourceBuffer, rawBuffer, len);
    }
    m_SourceBuffer[len]     = '\n';
    m_SourceBuffer[len + 1] = '\0';
    m_SourceLength          = len;

    gi.FS_FreeFile(rawBuffer);
    ResetLineOffsets();
    return true;
}

bool AbstractScript::FindSourceInfo(const unsigned char *codePos, sourceinfo_t& outInfo) const
{
    if (m_ProgToSource) {
        const sourceinfo_t *found = m_ProgToSource->findKeyValue(codePos);
        if (!found) {
            return false;
        }
        outInfo = *found;
        return true;
    }

    if (!m_CompactProgToSource.empty() && m_CompactProgBase && codePos >= m_CompactProgBase) {
        const uintptr_t diff = static_cast<uintptr_t>(codePos - m_CompactProgBase);
        if (diff <= UINT32_MAX) {
            const uint32_t offset = static_cast<uint32_t>(diff);
            const auto     it     = std::lower_bound(
                m_CompactProgToSource.begin(),
                m_CompactProgToSource.end(),
                offset,
                [](const prog_source_entry_t& entry, uint32_t target) { return entry.codeOffset < target; }
            );
            if (it != m_CompactProgToSource.end() && it->codeOffset == offset) {
                outInfo.sourcePos    = it->sourcePos;
                outInfo.startLinePos = 0;
                outInfo.column       = it->column;
                outInfo.line         = it->line;
                return true;
            }
        }
    }

    return false;
}

bool AbstractScript::GetSourceAt(size_t sourcePos, str *sourceLine, int& column, int& line)
{
    if (sourcePos == static_cast<size_t>(static_cast<unsigned int>(-1))) {
        return false;
    }

    if (!m_SourceBuffer && !EnsureSourceBuffer()) {
        return false;
    }

    if (sourcePos >= m_SourceLength) {
        return false;
    }

    EnsureLineOffsets();

    const size_t numLines = m_LineOffsets.size();
    size_t       lineIdx  = 0;

    if (sourcePos <= m_SourceScanLen) {
        if (m_LastLineIdx < numLines && sourcePos >= m_LineOffsets[m_LastLineIdx]
            && (m_LastLineIdx + 1 == numLines || sourcePos < m_LineOffsets[m_LastLineIdx + 1])) {
            lineIdx = m_LastLineIdx;
        } else {
            const auto it =
                std::upper_bound(m_LineOffsets.begin(), m_LineOffsets.end(), static_cast<uint32_t>(sourcePos));
            lineIdx       = static_cast<size_t>(it - m_LineOffsets.begin()) - 1;
            m_LastLineIdx = lineIdx;
        }

        line   = static_cast<int>(lineIdx) + 1;
        column = static_cast<int>(sourcePos - m_LineOffsets[lineIdx]);

        if (sourceLine) {
            const size_t posLine =
                (column == 0 && lineIdx > 0) ? m_LineOffsets[lineIdx - 1] : m_LineOffsets[lineIdx];
            const char *p = m_SourceBuffer + (sourcePos > 0 ? sourcePos - 1 : 0);
            while (*p != '\0' && *p != '\r' && *p != '\n') {
                p++;
            }
            const size_t lineLen = static_cast<size_t>(p - (m_SourceBuffer + posLine));
            *sourceLine          = str(m_SourceBuffer + posLine, lineLen);
        }
    } else {
        const auto it =
            std::upper_bound(m_LineOffsets.begin(), m_LineOffsets.end(), static_cast<uint32_t>(m_SourceScanLen));
        lineIdx       = static_cast<size_t>(it - m_LineOffsets.begin()) - 1;
        m_LastLineIdx = lineIdx;

        line   = static_cast<int>(lineIdx) + 1;
        column = static_cast<int>(m_SourceScanLen - m_LineOffsets[lineIdx]) + 1;

        if (sourceLine) {
            const size_t posLine = m_LineOffsets[lineIdx];
            const size_t lineLen = m_SourceScanLen - posLine;
            *sourceLine          = str(m_SourceBuffer + posLine, lineLen);
        }
    }

    return true;
}

bool AbstractScript::GetSourceAt(const unsigned char *sourcePos, str *sourceLine, int& column, int& line)
{
    sourceinfo_t codePos;
    if (!FindSourceInfo(sourcePos, codePos)) {
        return false;
    }

    if (!sourceLine && !m_SourceBuffer && codePos.line > 0) {
        column = codePos.column;
        line   = codePos.line;
        return true;
    }

    return GetSourceAt(codePos.sourcePos, sourceLine, column, line);
}

void AbstractScript::PrintSourcePos(sourceinfo_t *sourcePos, bool dev)
{
    int line;
    int column;
    str sourceLine;

    if (GetSourceAt(sourcePos->sourcePos, &sourceLine, column, line)) {
        PrintSourcePos(sourceLine, column, line, dev);
    } else {
        gi.DPrintf(
            "file '%s', source pos %d line %d column %d:\n",
            Filename().c_str(),
            sourcePos->sourcePos,
            sourcePos->line,
            sourcePos->column
        );
    }
}

void AbstractScript::PrintSourcePos(size_t sourcePos, bool dev)
{
    int line;
    int column;
    str sourceLine;

    if (GetSourceAt(sourcePos, &sourceLine, column, line)) {
        PrintSourcePos(sourceLine, column, line, dev);
    } else {
        gi.DPrintf("file '%s', source pos %d:\n", Filename().c_str(), sourcePos);
    }
}

void AbstractScript::PrintSourcePos(unsigned char *m_pCodePos, bool dev)
{
    sourceinfo_t codePos;
    if (!FindSourceInfo(m_pCodePos, codePos)) {
        return;
    }

    PrintSourcePos(&codePos, dev);
}

void AbstractScript::PrintSourcePos(str sourceLine, int column, int line, bool dev)
{
    int i;
    str markerLine = "";

    for (i = 0; i < column; i++) {
        markerLine.append(sourceLine[i]);
    }

    markerLine.append("^");

    gi.DPrintf("(%s, %d):\n%s\n%s\n", Filename().c_str(), line, sourceLine.c_str(), markerLine.c_str());
}

AbstractScript::AbstractScript()
{
    m_ProgToSource         = NULL;
    m_CompactProgBase      = NULL;
    m_bLazySourceAttempted = false;
    m_SourceBuffer         = NULL;
    m_SourceLength         = 0;
    m_LineOffsetsBuffer    = NULL;
    m_LineOffsetsLength    = 0;
    m_SourceScanLen        = 0;
    m_LastLineIdx          = 0;
}

StateScript::StateScript()
{
    m_Parent = NULL;
}

template<>
void con_set<const_str, script_label_t>::Entry::Archive(Archiver& arc)
{
    unsigned int offset;

    Director.ArchiveString(arc, key);

    if (arc.Saving()) {
        offset = value.codepos - current_progBuffer;
        arc.ArchiveUnsigned(&offset);
    } else {
        arc.ArchiveUnsigned(&offset);
        value.codepos = current_progBuffer + offset;
        value.key     = key;
    }

    arc.ArchiveBool(&value.isprivate);
}

void StateScript::Archive(Archiver& arc)
{
    label_list.Archive(arc);
}

bool StateScript::AddLabel(const_str label, unsigned char *pos, bool private_section)
{
    if (label_list.findKeyValue(label)) {
        return false;
    }

    script_label_t& s = label_list.addKeyValue(label);

    s.codepos   = pos;
    s.key       = label;
    s.isprivate = private_section;

    if (!label_list.findKeyValue(STRING_NULL)) {
        label_list.addKeyValue(STRING_NULL) = s;
    }

    return true;
}

bool StateScript::AddLabel(str label, unsigned char *pos, bool private_section)
{
    return AddLabel(Director.AddString(label), pos, private_section);
}

void StateScript::ClearLabels()
{
    label_list.clear();
}

void StateScript::ReserveLabels(unsigned int count)
{
    if (count > 1) {
        label_list.resize(static_cast<int>(count));
    }
}

void StateScript::AddLabelRaw(const_str mapKey, const_str valueKey, unsigned char *pos, bool private_section)
{
    script_label_t& s = label_list.addKeyValue(mapKey);

    s.codepos   = pos;
    s.key       = valueKey;
    s.isprivate = private_section;
}

unsigned char *StateScript::FindLabel(const_str label)
{
    script_label_t *s;
    ScriptClass    *scriptClass;
    GameScript     *script;

    s = label_list.findKeyValue(label);

    if (s) {
        // check if the label is a private function
        if (s->isprivate) {
            scriptClass = Director.CurrentScriptClass();

            if (scriptClass) {
                script = scriptClass->GetScript();

                // now check if the label's statescript matches this statescript
                if ((&script->m_State) != this) {
                    ScriptError("Cannot call a private function.");
                    return NULL;
                }
            }
        }

        return s->codepos;
    } else {
        return NULL;
    }
}

unsigned char *StateScript::FindLabel(str label)
{
    return FindLabel(Director.AddString(label));
}

const_str StateScript::NearestLabel(unsigned char *pos)
{
    unsigned int                                    offset  = pos - m_Parent->m_ProgBuffer;
    unsigned int                                    bestOfs = 0;
    const_str                                       label   = STRING_NULL;
    con_set_enum<const_str, script_label_t>         en      = label_list;
    con_set_enum<const_str, script_label_t>::Entry *entry;

    for (entry = en.NextElement(); entry; entry = en.NextElement()) {
        const script_label_t& l = entry->value;

        if ((l.codepos - m_Parent->m_ProgBuffer) >= bestOfs) {
            bestOfs = l.codepos - m_Parent->m_ProgBuffer;

            if (bestOfs > offset) {
                break;
            }

            label = l.key;
        }
    }

    return label;
}

GameScript::GameScript()
{
    m_Filename     = STRING_NULL;
    successCompile = false;

    m_ProgBuffer     = NULL;
    m_ProgLength     = 0;
    m_bPrecompiled   = false;
    m_bCacheEligible = true;

    requiredStackSize = 0;

    m_State.m_Parent = this;
}

GameScript::GameScript(const char *filename)
{
    m_Filename     = Director.AddString(filename);
    successCompile = false;

    m_ProgBuffer     = NULL;
    m_ProgLength     = 0;
    m_ProgToSource   = NULL;
    m_bPrecompiled   = false;
    m_bCacheEligible = true;

    m_SourceBuffer = NULL;
    m_SourceLength = 0;

    requiredStackSize = 0;

    m_State.m_Parent = this;
}

GameScript::~GameScript()
{
    Close();
}

struct pfixup_t {
    bool          isString;
    unsigned int *ptr;
};

static Container<const_str>  archivedEvents;
static Container<const_str>  archivedStrings;
static Container<pfixup_t *> archivedPointerFixup;

void ArchiveOpcode(Archiver& arc, unsigned char *code)
{
    unsigned int index;

    arc.ArchiveByte(code);

    switch (*code) {
    case OP_STORE_NIL:
    case OP_STORE_NULL:
    case OP_DONE:
        break;

    case OP_EXEC_CMD_COUNT1:
    case OP_EXEC_CMD_METHOD_COUNT1:
    case OP_EXEC_METHOD_COUNT1:
        arc.ArchiveByte(code + 1);
        goto __exec;

    case OP_EXEC_CMD0:
    case OP_EXEC_CMD1:
    case OP_EXEC_CMD2:
    case OP_EXEC_CMD3:
    case OP_EXEC_CMD4:
    case OP_EXEC_CMD5:
    case OP_EXEC_CMD_METHOD0:
    case OP_EXEC_CMD_METHOD1:
    case OP_EXEC_CMD_METHOD2:
    case OP_EXEC_CMD_METHOD3:
    case OP_EXEC_CMD_METHOD4:
    case OP_EXEC_CMD_METHOD5:
    case OP_EXEC_METHOD0:
    case OP_EXEC_METHOD1:
    case OP_EXEC_METHOD2:
    case OP_EXEC_METHOD3:
    case OP_EXEC_METHOD4:
    case OP_EXEC_METHOD5:
        code--;
    __exec:
        if (!arc.Loading()) {
            index = archivedEvents.AddUniqueObject(*reinterpret_cast<const_str *>(code + 2));
        }

        arc.ArchiveUnsigned(&index);

        if (arc.Loading()) {
            pfixup_t *p = new pfixup_t;

            p->isString = false;
            p->ptr      = reinterpret_cast<unsigned int *>(code + 2);

            *reinterpret_cast<unsigned int *>(code + 2) = index;
            archivedPointerFixup.AddObject(p);
        }
        break;

    case OP_LOAD_FIELD_VAR:
    case OP_LOAD_GAME_VAR:
    case OP_LOAD_GROUP_VAR:
    case OP_LOAD_LEVEL_VAR:
    case OP_LOAD_LOCAL_VAR:
    case OP_LOAD_OWNER_VAR:
    case OP_LOAD_PARM_VAR:
    case OP_LOAD_SELF_VAR:
    case OP_LOAD_STORE_GAME_VAR:
    case OP_LOAD_STORE_GROUP_VAR:
    case OP_LOAD_STORE_LEVEL_VAR:
    case OP_LOAD_STORE_LOCAL_VAR:
    case OP_LOAD_STORE_OWNER_VAR:
    case OP_LOAD_STORE_PARM_VAR:
    case OP_LOAD_STORE_SELF_VAR:
    case OP_STORE_FIELD:
    case OP_STORE_FIELD_REF:
    case OP_STORE_GAME_VAR:
    case OP_STORE_GROUP_VAR:
    case OP_STORE_LEVEL_VAR:
    case OP_STORE_LOCAL_VAR:
    case OP_STORE_OWNER_VAR:
    case OP_STORE_PARM_VAR:
    case OP_STORE_SELF_VAR:
    case OP_STORE_STRING:
        if (!arc.Loading()) {
            index = archivedStrings.AddUniqueObject(*reinterpret_cast<const_str *>(code + 1));
        }

        arc.ArchiveUnsigned(&index);

        if (arc.Loading()) {
            pfixup_t *p = new pfixup_t;

            p->isString = true;
            p->ptr      = reinterpret_cast<unsigned int *>(code + 1);

            *reinterpret_cast<unsigned int *>(code + 1) = index;
            archivedPointerFixup.AddObject(p);
        }
        break;

    default:
        if (OpcodeLength(*code) > 1) {
            arc.ArchiveRaw(code + 1, OpcodeLength(*code) - 1);
        }
    }
}

template<>
void con_set<unsigned char *, sourceinfo_t>::Entry::Archive(Archiver& arc)
{
    unsigned int offset;

    if (arc.Loading()) {
        arc.ArchiveUnsigned(&offset);
        key = current_progBuffer + offset;
    } else {
        offset = key - current_progBuffer;
        arc.ArchiveUnsigned(&offset);
    }

    arc.ArchiveUnsigned(&value.sourcePos);
    arc.ArchiveInteger(&value.column);
    arc.ArchiveInteger(&value.line);
}

void GameScript::Archive(Archiver& arc)
{
    /*
	int count = 0, i;
	unsigned char *p, *code_pos, *code_end;
	const_str s;
	command_t *c, cmd;

	arc.ArchiveSize( ( long * )&m_ProgLength );

	if( arc.Saving() )
	{
		p = m_ProgBuffer;
		current_progBuffer = m_ProgBuffer;

		// archive opcodes
		while( *p != OP_DONE )
		{
			ArchiveOpcode( arc, p );

			p += OpcodeLength( *p );
		}

		ArchiveOpcode( arc, p );

		// archive string dictionary list
		i = archivedStrings.NumObjects();
		arc.ArchiveInteger( &i );

		for( ; i > 0; i-- )
		{
			Director.ArchiveString( arc, archivedStrings.ObjectAt( i ) );
		}

		// archive event list
		i = archivedEvents.NumObjects();
		arc.ArchiveInteger( &i );

		for( ; i > 0; i-- )
		{
			c = Event::GetEventInfo( archivedEvents.ObjectAt( i ) );

			arc.ArchiveString( &c->command );
			arc.ArchiveInteger( &c->flags );
			arc.ArchiveByte( &c->type );
		}
	}
	else
	{
		m_ProgBuffer = ( unsigned char * )gi.Malloc( m_ProgLength );
		code_pos = m_ProgBuffer;
		code_end = m_ProgBuffer + m_ProgLength;

		current_progBuffer = m_ProgBuffer;

		do
		{
			ArchiveOpcode( arc, code_pos );

			code_pos += OpcodeLength( *code_pos );
		} while( *code_pos != OP_DONE && arc.NoErrors() );

		if( !arc.NoErrors() )
		{
			return;
		}

		// retrieve the string dictionary list
		arc.ArchiveInteger( &i );
		archivedStrings.Resize( i + 1 );

		for( ; i > 0; i-- )
		{
			Director.ArchiveString( arc, s );
			archivedStrings.AddObjectAt( i, s );
		}

		// retrieve the event list
		arc.ArchiveInteger( &i );
		archivedEvents.Resize( i + 1 );

		for( ; i > 0; i-- )
		{
			arc.ArchiveString( &cmd.command );
			arc.ArchiveInteger( &cmd.flags );
			arc.ArchiveByte( &cmd.type );

			archivedEvents.AddObjectAt( i, Event::GetEventWithFlags( cmd.command, cmd.flags, cmd.type ) );
		}

		// fix program string/event pointers
		for( i = archivedPointerFixup.NumObjects(); i > 0; i-- )
		{
			pfixup_t *fixup = archivedPointerFixup.ObjectAt( i );

			if( fixup->isString )
			{
				*fixup->ptr = archivedStrings.ObjectAt( *fixup->ptr );
			}
			else
			{
				*fixup->ptr = archivedEvents.ObjectAt( *fixup->ptr );
			}

			delete fixup;
		}

		successCompile = true;
	}

	// cleanup
	archivedStrings.FreeObjectList();
	archivedEvents.FreeObjectList();
	archivedPointerFixup.FreeObjectList();

	if( !arc.Loading() )
	{
		if( m_ProgToSource )
		{
			count = m_ProgToSource->size();
			arc.ArchiveInteger( &count );

			m_ProgToSource->Archive( arc );
		}
		else
		{
			arc.ArchiveInteger( &count );
		}
	}
	else
	{
		arc.ArchiveInteger( &count );

		if( count )
		{
			m_ProgToSource = new con_set < unsigned char *, sourceinfo_t >;
			m_ProgToSource->Archive( arc );
		}
	}

	arc.ArchiveUnsigned( &requiredStackSize );
	arc.ArchiveBool( &m_bPrecompiled );

	if( !m_bPrecompiled && arc.Loading() )
	{
		fileHandle_t filehandle = NULL;

		m_SourceLength = gi.FS_ReadFile( Filename().c_str(), ( void ** )&m_SourceBuffer, true );

		if( m_SourceLength > 0 )
		{
			m_SourceBuffer = ( char * )gi.Malloc( m_SourceLength );

			gi.FS_Read( m_SourceBuffer, m_SourceLength, filehandle );
			gi.FS_FCloseFile( filehandle );
		}
	}

	m_State.Archive( arc );

	current_progBuffer = NULL;*/
}

void GameScript::Archive(Archiver& arc, GameScript *& scr)
{
    str filename;

    if (arc.Saving()) {
        if (scr) {
            filename = scr->Filename();
        } else {
            filename = "";
        }

        arc.ArchiveString(&filename);
    } else {
        arc.ArchiveString(&filename);

        if (filename != "") {
            scr = Director.GetScript(filename);
        } else {
            scr = NULL;
        }
    }
}

void GameScript::ArchiveCodePos(Archiver& arc, unsigned char **codePos)
{
    int pos = 0;
    str filename;

    if (arc.Saving() && *codePos && !GetCodePos(*codePos, filename, pos)) {
        arc.FileError("Invalid script instruction pointer");
        return;
    }

    arc.ArchiveInteger(&pos);
    arc.ArchiveString(&filename);

    if (arc.Loading() && arc.NoErrors()) {
        if (filename == "") {
            // Older archives also use an empty filename for a null previous instruction.
            *codePos = NULL;
        } else if (!SetCodePos(*codePos, filename, pos)) {
            *codePos = NULL;
            arc.FileError("Invalid saved instruction offset %d for script %s", pos, filename.c_str());
        }
    }
}

void GameScript::Close(void)
{
    // Free up catch blocks
    for (int i = m_CatchBlocks.NumObjects(); i > 0; i--) {
        delete m_CatchBlocks.ObjectAt(i);
    }

    // Added in OPM
    //  Free up allocated state scripts
    for (int i = m_StateScripts.NumObjects(); i > 0; i--) {
        delete m_StateScripts.ObjectAt(i);
    }

    m_StateScripts.FreeObjectList();
    m_CatchBlocks.FreeObjectList();

    if (m_ProgToSource) {
        delete m_ProgToSource;
        m_ProgToSource = NULL;
    }

    if (m_ProgBuffer) {
        gi.Free(m_ProgBuffer);
        m_ProgBuffer = NULL;
    }

    if (m_SourceBuffer) {
        gi.Free(m_SourceBuffer);
        m_SourceBuffer = NULL;
    }

    m_ProgLength           = 0;
    m_SourceLength         = 0;
    m_bPrecompiled         = false;
    m_bCacheEligible       = true;
    m_CompactProgBase      = NULL;
    m_bLazySourceAttempted = false;
    ResetLineOffsets();
    std::vector<uint32_t>().swap(m_LineOffsets);
    std::vector<prog_source_entry_t>().swap(m_CompactProgToSource);
}

void GameScript::Load(const void *sourceBuffer, size_t sourceLength)
{
    size_t nodeLength;
    char  *m_PreprocessedBuffer;

    ResetLineOffsets();
    m_CompactProgToSource.clear();
    m_CompactProgBase      = NULL;
    m_bLazySourceAttempted = true;
    m_bCacheEligible       = true;

    m_SourceBuffer = (char *)gi.Malloc(sourceLength + 2);
    m_SourceLength = sourceLength;

    // Original mohaa doesn't reallocate the input string to append a newline
    // This is a temporary workaround to handle the absolute disaster of newlines
    // Both the lexer and grammar are extremely abhorrent at handling newlines followed by an EOF
    m_SourceBuffer[sourceLength]     = '\n';
    m_SourceBuffer[sourceLength + 1] = 0;

    if (sourceLength > 0 && sourceBuffer) {
        memcpy(m_SourceBuffer, sourceBuffer, sourceLength);
    }

    Compiler.Reset();

    m_PreprocessedBuffer = Compiler.Preprocess(m_SourceBuffer);
    if (!Compiler.Parse(this, m_PreprocessedBuffer, "script", nodeLength)) {
        gi.DPrintf2("^~^~^ Script file compile error:  Couldn't parse '%s'\n", Filename().c_str());
        return Close();
    }

    if (nodeLength == 0) {
        // No code, assume success
        requiredStackSize = 0;
        successCompile    = true;
        return;
    }

    Compiler.Preclean(m_PreprocessedBuffer);

    m_ProgBuffer = (unsigned char *)gi.Malloc(nodeLength);

    if (!Compiler.Compile(this, m_ProgBuffer, m_ProgLength)) {
        gi.DPrintf2("^~^~^ Script file compile error:  Couldn't compile '%s'\n", Filename().c_str());
        return Close();
    }

    if (Compiler.hasUnsupportedOpcode) {
        m_bCacheEligible = false;
    }

    requiredStackSize = Compiler.m_iInternalMaxVarStackOffset + 9 * Compiler.m_iMaxExternalVarStackOffset + 1;

    successCompile = true;
}

bool GameScript::GetCodePos(unsigned char *codePos, str& filename, int& pos)
{
    const uintptr_t offset = (uintptr_t)codePos - (uintptr_t)m_ProgBuffer;
    if (m_ProgBuffer && offset < m_ProgLength && offset <= INT_MAX) {
        pos = static_cast<int>(offset);
        filename = Filename();
        return true;
    } else {
        return false;
    }
}

bool GameScript::SetCodePos(unsigned char *& codePos, str& filename, int pos)
{
    if (Filename() == filename && m_ProgBuffer && pos >= 0 && static_cast<size_t>(pos) < m_ProgLength) {
        codePos = m_ProgBuffer + pos;
        return true;
    } else {
        return false;
    }
}

unsigned int GameScript::GetRequiredStackSize(void)
{
    return requiredStackSize;
}

qboolean GameScript::labelExists(const char *name)
{
    str labelname;

    // if we got passed a NULL than that means just run the script so of course it exists
    if (!name) {
        return true;
    }

    if (m_State.FindLabel(name)) {
        return true;
    }

    return false;
}

StateScript *GameScript::CreateCatchStateScript(unsigned char *try_begin_code_pos, unsigned char *try_end_code_pos)
{
    CatchBlock *catchBlock = new CatchBlock;

    catchBlock->m_TryStartCodePos = try_begin_code_pos;
    catchBlock->m_TryEndCodePos   = try_end_code_pos;

    m_CatchBlocks.AddObject(catchBlock);

    return &catchBlock->m_StateScript;
}

StateScript *GameScript::CreateSwitchStateScript(void)
{
    StateScript *stateScript = new StateScript;

    m_StateScripts.AddObject(stateScript);

    return stateScript;
}

StateScript *GameScript::GetCatchStateScript(unsigned char *in, unsigned char *& out)
{
    CatchBlock *catchBlock;
    CatchBlock *bestCatchBlock = NULL;

    for (int i = m_CatchBlocks.NumObjects(); i > 0; i--) {
        catchBlock = m_CatchBlocks.ObjectAt(i);

        if (in >= catchBlock->m_TryStartCodePos && in < catchBlock->m_TryEndCodePos) {
            if (!bestCatchBlock || catchBlock->m_TryEndCodePos < bestCatchBlock->m_TryEndCodePos) {
                bestCatchBlock = catchBlock;
            }
        }
    }

    if (bestCatchBlock) {
        out = bestCatchBlock->m_TryEndCodePos;

        return &bestCatchBlock->m_StateScript;
    } else {
        return NULL;
    }
}

bool GameScript::ScriptCheck(void)
{
    if (g_scriptcheck->integer == 1) {
        return true;
    }

    if (g_scriptcheck->integer == 2 || g_scriptcheck->integer == 3) {
        if (strstr(Filename().c_str(), "anim/") != Filename().c_str()) {
            return true;
        }
    }
    if (g_scriptcheck->integer == 3) {
        if (strstr(Filename().c_str(), "global/") != Filename().c_str()) {
            return true;
        }
    }
    return false;
}

ScriptThreadLabel::ScriptThreadLabel()
{
    m_Script = NULL;
    m_Label  = STRING_EMPTY;
}

ScriptThread *ScriptThreadLabel::Create(Listener *listener) const
{
    ScriptClass  *scriptClass;
    ScriptThread *thread;

    if (!m_Script) {
        return NULL;
    }

    scriptClass = NULL;
    thread      = NULL;

    try {
        scriptClass = new ScriptClass(m_Script, listener);
        thread      = new ScriptThread(scriptClass, m_Script->m_State.FindLabel(m_Label));
    } catch (...) {
        if (scriptClass) {
            delete scriptClass;
        }

        if (thread) {
            delete thread;
        }

        throw;
    }

    return thread;
}

void ScriptThreadLabel::Execute(Listener *listener) const
{
    if (!m_Script) {
        return;
    }

    ScriptThread *thread = Create(listener);

    if (thread) {
        thread->Execute();
    }
}

void ScriptThreadLabel::Execute(Listener *listener, Event& ev) const
{
    if (!m_Script) {
        return;
    }

    ScriptThread *thread = Create(listener);

    if (thread) {
        thread->Execute(ev);
    }
}

void ScriptThreadLabel::Execute(Listener *listener, Event *ev) const
{
    Execute(listener, *ev);
}

void ScriptThreadLabel::Execute(
    Listener *pSelf, const SafePtr<Listener>& listener, const SafePtr<Listener>& param
) const
{
    if (!m_Script) {
        return;
    }

    ScriptVariable params[2];

    params[0].setListenerValue(listener);
    params[1].setListenerValue(param);

    ScriptClass  *scriptClass = new ScriptClass(m_Script, pSelf);
    ScriptThread *thread      = Director.CreateScriptThread(scriptClass, m_Label);

    if (thread) {
        thread->Execute(params, 2);
    }
}

void ScriptThreadLabel::Clear()
{
    m_Script = NULL;
    m_Label  = STRING_EMPTY;
}

void ScriptThreadLabel::Set(const char *label)
{
    str   script;
    char  buffer[1023];
    char *p          = buffer;
    int   i          = 0;
    bool  foundLabel = false;

    if (!label || !*label) {
        m_Script = NULL;
        m_Label  = STRING_EMPTY;
        return;
    }

    Q_strncpyz(buffer, label, sizeof(buffer));

    while (true) {
        if (p[0] == ':' && p[1] == ':') {
            *p = '\0';

            script     = buffer;
            m_Label    = Director.AddString(&p[2]);
            foundLabel = true;

            break;
        }

        p++;
        i++;

        if (*p == '\0') {
            break;
        }

        if (i >= 1023) {
            //we didn't find label but this is how it works.
            //the whole string is the label
            m_Label    = Director.AddString(buffer);
            script     = buffer;
            foundLabel = true;
            break;
        }
    }

    if (!foundLabel) {
        script  = level.m_mapscript;
        m_Label = Director.AddString(buffer);
    }

    m_Script = Director.GetGameScript(script);

    if (!m_Script->m_State.FindLabel(m_Label)) {
        str l = Director.GetString(m_Label);

        m_Script = NULL;
        m_Label  = STRING_EMPTY;

        ScriptError("^~^~^ Could not find label '%s' in '%s'", l.c_str(), script.c_str());
    }
}

void ScriptThreadLabel::Set(const_str label)
{
    return Set(Director.GetString(label));
}

void ScriptThreadLabel::SetScript(const ScriptVariable& label)
{
    switch (label.GetType()) {
    case VARIABLE_STRING:
        m_Script = Director.GetGameScript(label.stringValue());
        m_Label  = STRING_EMPTY;
        break;
    case VARIABLE_CONSTSTRING:
        m_Script = Director.GetGameScript(label.constStringValue());
        m_Label  = STRING_EMPTY;
        break;
    case VARIABLE_NONE:
        m_Script = NULL;
        m_Label  = STRING_EMPTY;
        break;
    case VARIABLE_CONSTARRAY:
        if (label.arraysize() > 1) {
            ScriptVariable *script    = label[1];
            ScriptVariable *labelname = label[2];

            if (script->GetType() == VARIABLE_CONSTSTRING) {
                m_Script = Director.GetGameScript(script->constStringValue());
            } else {
                m_Script = Director.GetGameScript(script->stringValue());
            }

            m_Label = labelname->constStringValue();
            break;
        }
    default:
        ScriptError("ScriptThreadLabel::SetScript: bad label type '%s'", label.GetTypeName());
        break;
    }

    if (m_Script && !m_Script->m_State.FindLabel(m_Label)) {
        const str& scriptName = m_Script->Filename();
        const str& labelName  = Director.GetString(m_Label);

        m_Script = NULL;
        m_Label  = STRING_EMPTY;

        ScriptError("^~^~^ Could not find label '%s' in '%s'", scriptName.c_str(), labelName.c_str());
    }
}

void ScriptThreadLabel::SetScript(const char *label)
{
    str   script;
    char  buffer[1023];
    char *p          = buffer;
    int   i          = 0;
    bool  foundLabel = false;

    if (!label || !*label) {
        m_Script = NULL;
        m_Label  = STRING_EMPTY;
        return;
    }

    Q_strncpyz(buffer, label, sizeof(buffer));

    script = buffer;
    while (true) {
        if (p[0] == ':' && p[1] == ':') {
            *p = '\0';

            m_Label    = Director.AddString(&p[2]);
            foundLabel = true;

            break;
        }

        p++;
        i++;

        if (*p == '\0') {
            m_Label    = STRING_EMPTY;
            foundLabel = true;
            break;
        }

        if (i >= 1023) {
            //we didn't find label so empty label
            m_Label    = STRING_EMPTY;
            foundLabel = false;
            break;
        }
    }

    m_Script = Director.GetGameScript(script);

    if (!m_Script->m_State.FindLabel(m_Label)) {
        str l = Director.GetString(m_Label);

        m_Script = NULL;
        m_Label  = STRING_EMPTY;

        ScriptError("^~^~^ Could not find label '%s' in '%s'", l.c_str(), script.c_str());
    }
}

void ScriptThreadLabel::SetScript(const_str label)
{
    SetScript(Director.GetString(label));
}

void ScriptThreadLabel::SetThread(const ScriptVariable& label)
{
    switch (label.GetType()) {
    case VARIABLE_STRING:
    case VARIABLE_CONSTSTRING:
        m_Script = Director.CurrentScriptClass()->GetScript();
        m_Label  = label.constStringValue();
        break;
    case VARIABLE_NONE:
        m_Script = NULL;
        m_Label  = STRING_EMPTY;
        break;
    case VARIABLE_CONSTARRAY:
        if (label.arraysize() > 1) {
            ScriptVariable *script    = label[1];
            ScriptVariable *labelname = label[2];

            if (script->GetType() == VARIABLE_CONSTSTRING) {
                m_Script = Director.GetGameScript(script->constStringValue());
            } else {
                m_Script = Director.GetGameScript(script->stringValue());
            }

            m_Label = labelname->constStringValue();
            break;
        }
    default:
        ScriptError("ScriptThreadLabel::SetThread: bad label type '%s'", label.GetTypeName());
        break;
    }

    if (m_Script && !m_Script->m_State.FindLabel(m_Label)) {
        const str& scriptName = m_Script->Filename();
        const str& labelName  = Director.GetString(m_Label);

        m_Script = NULL;
        m_Label  = STRING_EMPTY;

        ScriptError("^~^~^ Could not find label '%s' in '%s'", scriptName.c_str(), labelName.c_str());
    }
}

bool ScriptThreadLabel::TrySet(const char *label)
{
    try {
        Set(label);
    } catch (const ScriptException& exc) {
        Com_Printf("%s\n", exc.string.c_str());
        return false;
    }

    return true;
}

bool ScriptThreadLabel::TrySet(const_str label)
{
    try {
        Set(label);
    } catch (const ScriptException& exc) {
        Com_Printf("%s\n", exc.string.c_str());
        return false;
    }

    return true;
}

bool ScriptThreadLabel::TrySetScript(const char *label)
{
    try {
        SetScript(label);
    } catch (const ScriptException& exc) {
        Com_Printf("%s\n", exc.string.c_str());
        return false;
    }

    return true;
}

bool ScriptThreadLabel::TrySetScript(const_str label)
{
    try {
        SetScript(label);
    } catch (const ScriptException& exc) {
        Com_Printf("%s\n", exc.string.c_str());
        return false;
    }

    return true;
}

void ScriptThreadLabel::GetScriptValue(ScriptVariable *var) const
{
    if (!m_Script) {
        var->Clear();
        return;
    }

    ScriptVariable var_array[2];

    var_array[0].setConstStringValue(m_Script->ConstFilename());
    var_array[1].setConstStringValue(m_Label);
    var->setConstArrayValue(var_array, 2);
}

bool ScriptThreadLabel::IsSet(void) const
{
    return m_Script != NULL;
}

bool ScriptThreadLabel::IsFile(const_str filename) const
{
    return m_Script && m_Script->ConstFilename() == filename && m_Label == STRING_EMPTY;
}

void ScriptThreadLabel::Archive(Archiver& arc)
{
    GameScript::Archive(arc, m_Script);

    Director.ArchiveString(arc, m_Label);
}

// ============================================================================
// Persistent Binary .scb Relocatable Morpheus Bytecode Disk Cache
// Path: <fs_homestatepath>/cache/v1/scr/<fnv1a64(canonical_path)>.scb
// ============================================================================

namespace {

static_assert(OP_MAX == 114, "Audit all Morpheus script opcodes for .scb bytecode cache relocations");
static_assert(sizeof(op_name_t) == sizeof(const_str), "op_name_t and const_str size mismatch");
static_assert(sizeof(op_ev_t) == sizeof(unsigned int), "op_ev_t must be 4 bytes");
static_assert(sizeof(StateScript *) == sizeof(void *), "StateScript* size must match void*");

static constexpr char     kScbMagic[8]        = {'O', 'M', 'S', 'C', 'B', '0', '0', '1'};
static constexpr uint32_t kScbFormatVersion   = 1u;
static constexpr uint32_t kScbEndianMarker    = 0x01020304u;
static constexpr uint32_t kScbMaxFileBytes    = 32u * 1024u * 1024u;
static constexpr uint32_t kScbNullStringIndex = 0xFFFFFFFFu;
static constexpr size_t   kScbStackReadBytes  = 65536u;

enum ScbKeyMode : uint8_t {
    kScbKeyModePakManifest = 1u,
    kScbKeyModeContentHash = 2u,
};

struct ScbHeader {
    char     magic[8];
    uint32_t version;
    uint32_t endian_marker;

    uint8_t  ptr_size;
    uint8_t  ev_size;
    uint8_t  const_str_size;
    uint8_t  key_mode;
    uint32_t flags;

    uint64_t event_def_schema_hash;
    uint64_t canonical_path_hash;
    uint64_t pak_manifest_hash_lo;
    uint64_t pak_manifest_hash_hi;
    uint64_t loose_stamp_hash;
    uint64_t content_fnv1a64;

    uint32_t loose_file_count;
    uint32_t source_length;
    uint32_t content_crc32;
    uint32_t total_size;
    uint32_t payload_crc32;
    uint32_t required_stack_size;

    uint32_t canonical_path_offset;
    uint32_t canonical_path_length;
    uint32_t prog_offset;
    uint32_t prog_length;

    uint32_t string_table_count;
    uint32_t string_table_offset;
    uint32_t string_blob_offset;
    uint32_t string_blob_size;

    uint32_t str_reloc_count;
    uint32_t str_reloc_offset;
    uint32_t switch_reloc_count;
    uint32_t switch_reloc_offset;

    uint32_t main_label_count;
    uint32_t main_labels_offset;
    uint32_t switch_table_count;
    uint32_t switch_tables_offset;

    uint32_t catch_block_count;
    uint32_t catch_blocks_offset;
    uint32_t aux_label_count;
    uint32_t aux_labels_offset;

    uint32_t prog_to_source_count;
    uint32_t prog_to_source_offset;
};
static_assert(sizeof(ScbHeader) == 184, "ScbHeader must be 184 bytes with no implicit padding");

struct ScbStringEntry {
    uint32_t offset;
    uint32_t length;
};
static_assert(sizeof(ScbStringEntry) == 8, "ScbStringEntry must be 8 bytes");

struct ScbRelocEntry {
    uint32_t prog_offset;
    uint32_t target_idx;
};
static_assert(sizeof(ScbRelocEntry) == 8, "ScbRelocEntry must be 8 bytes");

struct ScbLabelEntry {
    uint32_t map_key_str_idx;
    uint32_t value_key_str_idx;
    uint32_t code_offset;
    uint32_t flags;
};
static_assert(sizeof(ScbLabelEntry) == 16, "ScbLabelEntry must be 16 bytes");

struct ScbStateTableDesc {
    uint32_t first_label;
    uint32_t label_count;
};
static_assert(sizeof(ScbStateTableDesc) == 8, "ScbStateTableDesc must be 8 bytes");

struct ScbCatchBlockDesc {
    uint32_t try_start_offset;
    uint32_t try_end_offset;
    uint32_t first_label;
    uint32_t label_count;
};
static_assert(sizeof(ScbCatchBlockDesc) == 16, "ScbCatchBlockDesc must be 16 bytes");

struct ScbProgSourceEntry {
    uint32_t code_offset;
    uint32_t source_pos;
    int32_t  column;
    int32_t  line;
};
static_assert(sizeof(ScbProgSourceEntry) == 16, "ScbProgSourceEntry must be 16 bytes");
static_assert(sizeof(prog_source_entry_t) == sizeof(ScbProgSourceEntry), "prog_source_entry_t size mismatch");
static_assert(
    offsetof(prog_source_entry_t, codeOffset) == offsetof(ScbProgSourceEntry, code_offset)
        && offsetof(prog_source_entry_t, sourcePos) == offsetof(ScbProgSourceEntry, source_pos)
        && offsetof(prog_source_entry_t, column) == offsetof(ScbProgSourceEntry, column)
        && offsetof(prog_source_entry_t, line) == offsetof(ScbProgSourceEntry, line),
    "prog_source_entry_t layout must match ScbProgSourceEntry"
);

inline char ScbAsciiLower(char c)
{
    return (c >= 'A' && c <= 'Z') ? static_cast<char>(c + ('a' - 'A')) : c;
}

inline int ScbAsciiIcmp(const char *a, const char *b)
{
    if (a == b) {
        return 0;
    }
    if (!a) {
        return -1;
    }
    if (!b) {
        return 1;
    }
    while (*a || *b) {
        const unsigned char ca = static_cast<unsigned char>(ScbAsciiLower(*a++));
        const unsigned char cb = static_cast<unsigned char>(ScbAsciiLower(*b++));
        if (ca != cb) {
            return static_cast<int>(ca) - static_cast<int>(cb);
        }
    }
    return 0;
}

inline size_t ScbAlignUp4(size_t v)
{
    return (v + 3u) & ~size_t(3u);
}

inline uint64_t ScbFnv1a64Update(uint64_t h, const void *data, size_t len)
{
    const auto *p = static_cast<const uint8_t *>(data);
    for (size_t i = 0; i < len; ++i) {
        h ^= static_cast<uint64_t>(p[i]);
        h *= 1099511628211ULL;
    }
    return h;
}

inline uint64_t ScbFnv1a64(const void *data, size_t len)
{
    return ScbFnv1a64Update(14695981039346656037ULL, data, len);
}

inline void ScbFnv1a64MixU32(uint64_t& h, uint32_t v)
{
    uint8_t le[4];
    le[0] = static_cast<uint8_t>(v & 0xFFu);
    le[1] = static_cast<uint8_t>((v >> 8) & 0xFFu);
    le[2] = static_cast<uint8_t>((v >> 16) & 0xFFu);
    le[3] = static_cast<uint8_t>((v >> 24) & 0xFFu);
    h     = ScbFnv1a64Update(h, le, sizeof(le));
}

inline void ScbFnv1a64MixU64(uint64_t& h, uint64_t v)
{
    uint8_t le[8];
    for (int i = 0; i < 8; ++i) {
        le[i] = static_cast<uint8_t>((v >> (i * 8)) & 0xFFu);
    }
    h = ScbFnv1a64Update(h, le, sizeof(le));
}

inline void ScbFnv1a64MixStr(uint64_t& h, const char *s, size_t len)
{
    ScbFnv1a64MixU64(h, static_cast<uint64_t>(len));
    if (len > 0 && s) {
        h = ScbFnv1a64Update(h, s, len);
    }
    const uint8_t sep = 0xFFu;
    h                 = ScbFnv1a64Update(h, &sep, 1);
}

inline void ScbFnv1a64MixCStr(uint64_t& h, const char *s)
{
    const size_t len = s ? std::strlen(s) : 0;
    ScbFnv1a64MixStr(h, s, len);
}

inline uint64_t ScbAvalanche64(uint64_t h)
{
    h ^= h >> 33;
    h *= 0xff51afd7ed558ccdULL;
    h ^= h >> 33;
    h *= 0xc4ceb9fe1a85ec53ULL;
    h ^= h >> 33;
    return h;
}

struct ScbHash128 {
    uint64_t lo = 14695981039346656037ULL;
    uint64_t hi = 0x9e3779b97f4a7c15ULL;

    void MixBytes(const void *data, size_t len)
    {
        const auto *p = static_cast<const uint8_t *>(data);
        for (size_t i = 0; i < len; ++i) {
            lo = (lo ^ static_cast<uint64_t>(p[i])) * 1099511628211ULL;
            hi = (hi ^ static_cast<uint64_t>(p[i] ^ 0x5Au)) * 0x9e3779b185ebca87ULL;
            hi ^= hi >> 31;
        }
    }

    void MixCStr(const char *s)
    {
        const size_t len = s ? std::strlen(s) : 0;
        uint8_t      le[8];
        for (int i = 0; i < 8; ++i) {
            le[i] = static_cast<uint8_t>((static_cast<uint64_t>(len) >> (i * 8)) & 0xFFu);
        }
        MixBytes(le, sizeof(le));
        if (len > 0) {
            MixBytes(s, len);
        }
        const uint8_t sep = 0xFFu;
        MixBytes(&sep, 1);
    }

    void Finalize()
    {
        lo = ScbAvalanche64(lo);
        hi ^= hi >> 30;
        hi *= 0xbf58476d1ce4e5b9ULL;
        hi ^= hi >> 27;
        hi *= 0x94d049bb133111ebULL;
        hi ^= hi >> 31;
    }
};

#if !SCB_USE_ARM_CRC32
struct ScbCrc32Tables {
    uint32_t t[4][256];

    ScbCrc32Tables()
    {
        for (uint32_t i = 0; i < 256u; ++i) {
            uint32_t c = i;
            for (int k = 0; k < 8; ++k) {
                c = (c & 1u) ? (0xEDB88320u ^ (c >> 1)) : (c >> 1);
            }
            t[0][i] = c;
        }
        for (uint32_t i = 0; i < 256u; ++i) {
            t[1][i] = (t[0][i] >> 8) ^ t[0][t[0][i] & 0xFFu];
            t[2][i] = (t[1][i] >> 8) ^ t[0][t[1][i] & 0xFFu];
            t[3][i] = (t[2][i] >> 8) ^ t[0][t[2][i] & 0xFFu];
        }
    }
};

inline uint32_t ScbComputeCrc32Software(const uint8_t *data, size_t len)
{
    static const ScbCrc32Tables tables;
    uint32_t                    crc = 0xFFFFFFFFu;
    size_t                      i   = 0;

    while (i + 4 <= len) {
        const uint32_t word = static_cast<uint32_t>(data[i]) | (static_cast<uint32_t>(data[i + 1]) << 8)
                            | (static_cast<uint32_t>(data[i + 2]) << 16) | (static_cast<uint32_t>(data[i + 3]) << 24);
        crc ^= word;
        crc = tables.t[3][crc & 0xFFu] ^ tables.t[2][(crc >> 8) & 0xFFu] ^ tables.t[1][(crc >> 16) & 0xFFu]
            ^ tables.t[0][(crc >> 24) & 0xFFu];
        i += 4;
    }
    while (i < len) {
        crc = tables.t[0][(crc ^ data[i]) & 0xFFu] ^ (crc >> 8);
        ++i;
    }
    return crc ^ 0xFFFFFFFFu;
}
#endif

inline uint32_t ScbComputeCrc32(const uint8_t *data, size_t len)
{
    if (!data || len == 0) {
        return 0u;
    }
#if SCB_USE_ARM_CRC32
    uint32_t crc = 0xFFFFFFFFu;
    size_t   i   = 0;
    while (i + 8 <= len) {
        uint64_t v = 0;
        std::memcpy(&v, data + i, sizeof(v));
        crc = __crc32d(crc, v);
        i += 8;
    }
    if (i + 4 <= len) {
        uint32_t v = 0;
        std::memcpy(&v, data + i, sizeof(v));
        crc = __crc32w(crc, v);
        i += 4;
    }
    if (i + 2 <= len) {
        uint16_t v = 0;
        std::memcpy(&v, data + i, sizeof(v));
        crc = __crc32h(crc, v);
        i += 2;
    }
    if (i < len) {
        crc = __crc32b(crc, data[i]);
    }
    return crc ^ 0xFFFFFFFFu;
#else
    return ScbComputeCrc32Software(data, len);
#endif
}

inline std::string ScbFormatHex16(uint64_t v)
{
    char buf[17];
    std::snprintf(buf, sizeof(buf), "%016llx", static_cast<unsigned long long>(v));
    return std::string(buf, 16);
}

inline std::string ScbJoinOsPath(const std::string& a, const std::string& b)
{
    if (a.empty()) {
        return b;
    }
    if (b.empty()) {
        return a;
    }
    std::string out = a;
    while (out.size() > 1 && (out.back() == '/' || out.back() == '\\')) {
#ifdef _WIN32
        if (out.size() == 3 && out[1] == ':') {
            break;
        }
#endif
        out.pop_back();
    }
    if (out.back() != '/' && out.back() != '\\') {
#ifdef _WIN32
        out.push_back('\\');
#else
        out.push_back('/');
#endif
    }
    out.append(b);
    return out;
}

inline bool ScbIsDirectory(const std::string& path)
{
    if (path.empty()) {
        return false;
    }
#ifdef _WIN32
    struct _stat64 st;
    if (_stat64(path.c_str(), &st) == 0) {
        return (st.st_mode & _S_IFDIR) != 0;
    }
#else
    struct stat st;
    if (stat(path.c_str(), &st) == 0) {
        return S_ISDIR(st.st_mode);
    }
#endif
    return false;
}

inline bool ScbEnsureDirHierarchy(const std::string& dirPath)
{
    if (dirPath.empty()) {
        return false;
    }
    if (ScbIsDirectory(dirPath)) {
        return true;
    }

    std::string cur;
    cur.reserve(dirPath.size());

    for (size_t i = 0; i < dirPath.size(); ++i) {
        const char ch = dirPath[i];
        cur.push_back(ch);

        const bool isSep = (ch == '/' || ch == '\\');
        const bool isEnd = (i + 1 == dirPath.size());
        if (!isSep && !isEnd) {
            continue;
        }

        std::string sub = cur;
        while (sub.size() > 1 && (sub.back() == '/' || sub.back() == '\\')) {
#ifdef _WIN32
            if (sub.size() == 3 && sub[1] == ':') {
                break;
            }
#endif
            sub.pop_back();
        }

        if (sub.empty() || sub == "/") {
            continue;
        }
#ifdef _WIN32
        if (sub.size() == 2 && sub[1] == ':') {
            continue;
        }
#endif

        if (!ScbIsDirectory(sub)) {
#ifdef _WIN32
            const int rc = _mkdir(sub.c_str());
#else
            const int rc = mkdir(sub.c_str(), 0755);
#endif
            if (rc != 0 && errno != EEXIST) {
                return false;
            }
        }
    }

    return ScbIsDirectory(dirPath);
}

inline const char *ScbGetCvarString(const char *name)
{
    const cvar_t *cv = gi.Cvar_Find ? gi.Cvar_Find(name) : NULL;
    return (cv && cv->string) ? cv->string : "";
}

inline bool ScbIsAssetCacheEnabled()
{
    cvar_t *cv = gi.Cvar_Find ? gi.Cvar_Find("com_assetCache") : NULL;
    if (!cv && gi.Cvar_Get) {
        cv = gi.Cvar_Get("com_assetCache", "1", CVAR_ARCHIVE);
    }
    return !cv || cv->integer != 0;
}

inline bool ScbNormalizeCanonicalPath(const char *rawPath, std::string& out)
{
    out.clear();
    if (!rawPath || !rawPath[0]) {
        return false;
    }
    if (std::strstr(rawPath, "..") != nullptr || std::strstr(rawPath, "::") != nullptr) {
        return false;
    }

    out.reserve(std::strlen(rawPath));
    for (const char *p = rawPath; *p; ++p) {
        char ch = *p;
        if (ch == '\\') {
            ch = '/';
        } else if (ch >= 'A' && ch <= 'Z') {
            ch = static_cast<char>(ch + ('a' - 'A'));
        }
        if (ch == '/') {
            if (out.empty()) {
                return false;
            }
            if (out.back() == '/') {
                continue;
            }
        }
        out.push_back(ch);
    }

    if (out.empty() || out.back() == '/') {
        return false;
    }
    return true;
}

inline bool ScbResolveCachePath(uint64_t canonicalPathHash, std::string& outDir, std::string& outPath)
{
    const char *baseDir = ScbGetCvarString("fs_homestatepath");
    if (!baseDir || !baseDir[0]) {
        baseDir = ScbGetCvarString("fs_homedatapath");
    }
    if (!baseDir || !baseDir[0]) {
        return false;
    }

    outDir  = ScbJoinOsPath(ScbJoinOsPath(ScbJoinOsPath(baseDir, "cache"), "v1"), "scr");
    outPath = ScbJoinOsPath(outDir, ScbFormatHex16(canonicalPathHash) + ".scb");
    return true;
}

static bool ScbWriteFileAtomic(const std::string& dirPath, const std::string& finalPath, const uint8_t *data, size_t size)
{
    static std::string           s_ensuredDir;
    static std::atomic<uint64_t> s_tmpCounter{0};

    if (s_ensuredDir != dirPath || !ScbIsDirectory(dirPath)) {
        if (!ScbEnsureDirHierarchy(dirPath)) {
            return false;
        }
        s_ensuredDir = dirPath;
    }

#ifdef _WIN32
    const unsigned long long pid = static_cast<unsigned long long>(_getpid());
#else
    const unsigned long long pid = static_cast<unsigned long long>(getpid());
#endif
    const unsigned long long seq = static_cast<unsigned long long>(s_tmpCounter.fetch_add(1, std::memory_order_relaxed));

    char suffix[64];
    std::snprintf(suffix, sizeof(suffix), ".tmp.%llu.%llu", pid, seq);
    const std::string tmpPath = finalPath + suffix;

#ifdef _WIN32
    FILE *fp = std::fopen(tmpPath.c_str(), "wb");
    if (!fp) {
        return false;
    }
    const size_t written = (size > 0) ? std::fwrite(data, 1, size, fp) : 0;
    const int    flushRc = std::fflush(fp);
    const int    closeRc = std::fclose(fp);
    if (written != size || flushRc != 0 || closeRc != 0) {
        std::remove(tmpPath.c_str());
        return false;
    }
    if (std::rename(tmpPath.c_str(), finalPath.c_str()) != 0) {
        std::remove(finalPath.c_str());
        if (std::rename(tmpPath.c_str(), finalPath.c_str()) != 0) {
            std::remove(tmpPath.c_str());
            return false;
        }
    }
    return true;
#else
    const int fd = open(tmpPath.c_str(), O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        return false;
    }

    size_t offset = 0;
    while (offset < size) {
        const ssize_t n = write(fd, data + offset, size - offset);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            close(fd);
            unlink(tmpPath.c_str());
            return false;
        }
        if (n == 0) {
            close(fd);
            unlink(tmpPath.c_str());
            return false;
        }
        offset += static_cast<size_t>(n);
    }

    if (close(fd) != 0) {
        unlink(tmpPath.c_str());
        return false;
    }

    if (rename(tmpPath.c_str(), finalPath.c_str()) != 0) {
        unlink(tmpPath.c_str());
        return false;
    }
    return true;
#endif
}

static bool ScbReadFileBytes(
    const std::string&    path,
    uint8_t              *stackBuf,
    size_t                stackBufSize,
    std::vector<uint8_t>& heapScratch,
    const uint8_t       *&outData,
    size_t               &outSize
)
{
    outData = nullptr;
    outSize = 0;

#ifndef _WIN32
    const int fd = open(path.c_str(), O_RDONLY);
    if (fd < 0) {
        return false;
    }
    struct stat st;
    if (fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size < static_cast<off_t>(sizeof(ScbHeader))
        || static_cast<uint64_t>(st.st_size) > kScbMaxFileBytes) {
        close(fd);
        return false;
    }

    const size_t fileSize = static_cast<size_t>(st.st_size);
    uint8_t     *dst      = nullptr;
    if (fileSize <= stackBufSize) {
        dst = stackBuf;
    } else {
        heapScratch.resize(fileSize);
        dst = heapScratch.data();
    }

    size_t offset = 0;
    while (offset < fileSize) {
        const ssize_t n = read(fd, dst + offset, fileSize - offset);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            close(fd);
            return false;
        }
        if (n == 0) {
            close(fd);
            return false;
        }
        offset += static_cast<size_t>(n);
    }
    close(fd);

    outData = dst;
    outSize = fileSize;
    return true;
#else
    FILE *fp = std::fopen(path.c_str(), "rb");
    if (!fp) {
        return false;
    }
    if (std::fseek(fp, 0, SEEK_END) != 0) {
        std::fclose(fp);
        return false;
    }
    const long fileLen = std::ftell(fp);
    if (fileLen < static_cast<long>(sizeof(ScbHeader)) || static_cast<uint64_t>(fileLen) > kScbMaxFileBytes) {
        std::fclose(fp);
        return false;
    }
    if (std::fseek(fp, 0, SEEK_SET) != 0) {
        std::fclose(fp);
        return false;
    }

    const size_t fileSize = static_cast<size_t>(fileLen);
    uint8_t     *dst      = nullptr;
    if (fileSize <= stackBufSize) {
        dst = stackBuf;
    } else {
        heapScratch.resize(fileSize);
        dst = heapScratch.data();
    }

    const size_t readBytes = std::fread(dst, 1, fileSize, fp);
    std::fclose(fp);
    if (readBytes != fileSize) {
        return false;
    }

    outData = dst;
    outSize = fileSize;
    return true;
#endif
}

// ============================================================================
// Deterministic 64-bit EventDef + Builtin Variable + Opcode Schema Hash
// ============================================================================

struct ScbEventSchemaRow {
    uint32_t    eventnum;
    uint8_t     type;
    int32_t     flags;
    std::string command;
    std::string formatspec;

    bool operator<(const ScbEventSchemaRow& other) const
    {
        if (eventnum != other.eventnum) {
            return eventnum < other.eventnum;
        }
        if (type != other.type) {
            return type < other.type;
        }
        if (flags != other.flags) {
            return flags < other.flags;
        }
        if (command != other.command) {
            return command < other.command;
        }
        return formatspec < other.formatspec;
    }
};

static bool     s_eventDefSchemaHashValid = false;
static uint64_t s_eventDefSchemaHash      = 0;

static bool ScbIsMutableStackOffsetOpcode(int op)
{
    return op == OP_EXEC_CMD_COUNT1 || op == OP_EXEC_CMD_METHOD_COUNT1 || op == OP_EXEC_METHOD_COUNT1
        || op == OP_LOAD_CONST_ARRAY1 || op == OP_FUNC;
}

static uint64_t ScbComputeEventDefSchemaHash()
{
    uint64_t h = 14695981039346656037ULL;

    ScbFnv1a64MixCStr(h, "OMSCB_EVENT_SCHEMA_V1");
    ScbFnv1a64MixU32(h, static_cast<uint32_t>(sizeof(void *)));
    ScbFnv1a64MixU32(h, static_cast<uint32_t>(sizeof(op_ev_t)));
    ScbFnv1a64MixU32(h, static_cast<uint32_t>(sizeof(const_str)));
    ScbFnv1a64MixU32(h, static_cast<uint32_t>(sizeof(Vector)));
    ScbFnv1a64MixU32(h, static_cast<uint32_t>(sizeof(short3)));

    // 1. Event::commandList (1..size) maps exact op_ev_t numbers to command name/type/flags
    const unsigned int cmdCount = Event::commandList.size();
    ScbFnv1a64MixU32(h, static_cast<uint32_t>(cmdCount));
    for (unsigned int evNum = 1; evNum <= cmdCount; ++evNum) {
        const command_t& cmd = Event::commandList[evNum];
        ScbFnv1a64MixU32(h, static_cast<uint32_t>(evNum));
        ScbFnv1a64MixU32(h, static_cast<uint32_t>(cmd.type));
        ScbFnv1a64MixU32(h, static_cast<uint32_t>(cmd.flags));
        ScbFnv1a64MixCStr(h, cmd.command ? cmd.command : "");
    }

    // 2. Event::eventDefList sorted deterministically (independent of ASLR Event* addresses)
    std::vector<ScbEventSchemaRow> rows;
    rows.reserve(Event::eventDefList.size());

    con_map_enum<Event *, EventDef> en = Event::eventDefList;
    for (en.NextValue(); en.CurrentValue() != NULL; en.NextValue()) {
        const EventDef *def = en.CurrentValue();
        const Event    *ev  = *en.CurrentKey();
        if (!def || !ev) {
            continue;
        }
        ScbEventSchemaRow row;
        row.eventnum   = static_cast<uint32_t>(ev->eventnum);
        row.type       = static_cast<uint8_t>(def->type);
        row.flags      = static_cast<int32_t>(def->flags);
        row.command    = def->command.c_str() ? def->command.c_str() : "";
        row.formatspec = def->formatspec ? def->formatspec : "";
        rows.push_back(std::move(row));
    }

    std::sort(rows.begin(), rows.end());
    ScbFnv1a64MixU32(h, static_cast<uint32_t>(rows.size()));
    for (const ScbEventSchemaRow& row : rows) {
        ScbFnv1a64MixU32(h, row.eventnum);
        ScbFnv1a64MixU32(h, static_cast<uint32_t>(row.type));
        ScbFnv1a64MixU32(h, static_cast<uint32_t>(row.flags));
        ScbFnv1a64MixStr(h, row.command.data(), row.command.size());
        ScbFnv1a64MixStr(h, row.formatspec.data(), row.formatspec.size());
    }

    // 3. Builtin listener class getter/setter bindings queried by ScriptCompiler::BuiltinReadVariable / BuiltinWriteVariable
    ClassDef *builtinClasses[5] = {
        Game::classinfostatic(),
        Level::classinfostatic(),
        ScriptThread::classinfostatic(),
        Parm::classinfostatic(),
        ScriptClass::classinfostatic(),
    };
    for (uint32_t ci = 0; ci < 5u; ++ci) {
        ClassDef *cls = builtinClasses[ci];
        ScbFnv1a64MixU32(h, ci);
        ScbFnv1a64MixCStr(h, (cls && cls->classname) ? cls->classname : "");
        if (!cls || !cls->responseLookup) {
            ScbFnv1a64MixU32(h, 0u);
            continue;
        }
        const int maxEv = std::min(static_cast<int>(cmdCount), cls->numEvents - 1);
        for (int evNum = 1; evNum <= maxEv; ++evNum) {
            const EventDef *def = cls->GetDef(evNum);
            if (def && (def->type == EV_GETTER || def->type == EV_SETTER)) {
                ScbFnv1a64MixU32(h, static_cast<uint32_t>(evNum));
                ScbFnv1a64MixU32(h, static_cast<uint32_t>(def->type));
                ScbFnv1a64MixU32(h, static_cast<uint32_t>(def->flags));
            }
        }
        ScbFnv1a64MixU32(h, 0xFFFFFFFFu);
    }

    // 4. Opcode table shape & fixed stack offsets
    ScbFnv1a64MixU32(h, static_cast<uint32_t>(OP_MAX));
    for (int op = 0; op < OP_MAX; ++op) {
        const char *opName = OpcodeName(op);
        ScbFnv1a64MixCStr(h, opName ? opName : "");
        ScbFnv1a64MixU32(h, static_cast<uint32_t>(OpcodeLength(op)));
        ScbFnv1a64MixU32(h, IsExternalOpcode(op) ? 1u : 0u);
        const int stackOfs = ScbIsMutableStackOffsetOpcode(op) ? -128 : OpcodeVarStackOffset(op);
        ScbFnv1a64MixU32(h, static_cast<uint32_t>(stackOfs));
    }

    h = ScbAvalanche64(h);
    return h ? h : 1ULL;
}

// ============================================================================
// Fast Per-Session Loose Override Detector (Zero Syscalls for PK3 Scripts)
// ============================================================================

struct ScbCachedDirEntry {
    std::string actualName;
    bool        isDir     = false;
    bool        ambiguous = false;
};

struct ScbCachedDirListing {
    bool                                               exists = false;
    bool                                               scanOk = false;
    std::string                                        osPath;
    std::unordered_map<std::string, ScbCachedDirEntry> entries;
};

struct ScbSearchRoot {
    std::string                                          osPath;
    std::unordered_map<std::string, ScbCachedDirListing> dirs;
};

class ScbLooseOverrideIndex
{
public:
    void Reset()
    {
        m_initialized = false;
        m_configSig.clear();
        m_roots.clear();
    }

    bool Probe(const std::string& canonicalPath, uint32_t& outLooseCount, uint64_t& outLooseStampHash)
    {
        outLooseCount     = 0;
        outLooseStampHash = 0;

        EnsureInitialized();
        if (m_roots.empty()) {
            return true;
        }

        // Split canonicalPath into path components (e.g. "maps/dm/mohdm1.scr" -> ["maps", "dm", "mohdm1.scr"])
        std::vector<std::string> parts;
        size_t                   start = 0;
        while (start < canonicalPath.size()) {
            const size_t slash = canonicalPath.find('/', start);
            if (slash == std::string::npos) {
                parts.emplace_back(canonicalPath.substr(start));
                break;
            }
            parts.emplace_back(canonicalPath.substr(start, slash - start));
            start = slash + 1;
        }
        if (parts.empty()) {
            return false;
        }

        uint64_t stampHash = 14695981039346656037ULL;
        uint32_t found     = 0;

        for (size_t rootIdx = 0; rootIdx < m_roots.size(); ++rootIdx) {
            ScbSearchRoot& root = m_roots[rootIdx];

            std::string relDir;
            std::string curOsDir = root.osPath;
            bool        matched  = true;

            // Walk directory components
            for (size_t i = 0; i + 1 < parts.size(); ++i) {
                const ScbCachedDirListing& listing = GetOrScanDir(root, relDir, curOsDir);
                if (!listing.scanOk) {
                    return false;
                }
                if (!listing.exists) {
                    matched = false;
                    break;
                }

                const auto it = listing.entries.find(parts[i]);
                if (it == listing.entries.end()) {
                    matched = false;
                    break;
                }
                if (it->second.ambiguous) {
                    return false;
                }
                if (!it->second.isDir) {
                    matched = false;
                    break;
                }

                if (!relDir.empty()) {
                    relDir.push_back('/');
                }
                relDir.append(parts[i]);
                curOsDir = ScbJoinOsPath(curOsDir, it->second.actualName);
            }

            if (!matched) {
                continue;
            }

            const ScbCachedDirListing& leafDir = GetOrScanDir(root, relDir, curOsDir);
            if (!leafDir.scanOk) {
                return false;
            }
            if (!leafDir.exists) {
                continue;
            }

            const auto fileIt = leafDir.entries.find(parts.back());
            if (fileIt == leafDir.entries.end()) {
                continue;
            }
            if (fileIt->second.ambiguous) {
                return false;
            }
            if (fileIt->second.isDir) {
                continue;
            }

            const std::string fullOsPath = ScbJoinOsPath(curOsDir, fileIt->second.actualName);
            uint64_t          fileSize   = 0;
            int64_t           mtimeSec   = 0;
            int64_t           mtimeNsec  = 0;
            uint64_t          inode      = 0;

#ifdef _WIN32
            struct _stat64 st;
            if (_stat64(fullOsPath.c_str(), &st) != 0) {
                return false;
            }
            if ((st.st_mode & _S_IFDIR) != 0) {
                continue;
            }
            fileSize  = static_cast<uint64_t>(st.st_size);
            mtimeSec  = static_cast<int64_t>(st.st_mtime);
            mtimeNsec = 0;
            inode     = 0;
#else
            struct stat st;
            if (stat(fullOsPath.c_str(), &st) != 0) {
                return false;
            }
            if (S_ISDIR(st.st_mode)) {
                continue;
            }
            fileSize = static_cast<uint64_t>(st.st_size);
            inode    = static_cast<uint64_t>(st.st_ino);
#    if defined(__APPLE__)
            mtimeSec  = static_cast<int64_t>(st.st_mtimespec.tv_sec);
            mtimeNsec = static_cast<int64_t>(st.st_mtimespec.tv_nsec);
#    elif defined(__linux__) || defined(__FreeBSD__) || defined(__NetBSD__) || defined(__OpenBSD__)
            mtimeSec  = static_cast<int64_t>(st.st_mtim.tv_sec);
            mtimeNsec = static_cast<int64_t>(st.st_mtim.tv_nsec);
#    else
            mtimeSec  = static_cast<int64_t>(st.st_mtime);
            mtimeNsec = 0;
#    endif
#endif

            ScbFnv1a64MixU32(stampHash, static_cast<uint32_t>(rootIdx));
            ScbFnv1a64MixStr(stampHash, fullOsPath.data(), fullOsPath.size());
            ScbFnv1a64MixU64(stampHash, fileSize);
            ScbFnv1a64MixU64(stampHash, static_cast<uint64_t>(mtimeSec));
            ScbFnv1a64MixU64(stampHash, static_cast<uint64_t>(mtimeNsec));
            ScbFnv1a64MixU64(stampHash, inode);
            ++found;
        }

        outLooseCount     = found;
        outLooseStampHash = (found > 0) ? ScbAvalanche64(stampHash) : 0ULL;
        return true;
    }

private:
    static void AddUniquePath(std::vector<std::string>& out, const char *val)
    {
        if (!val || !val[0]) {
            return;
        }
        for (const std::string& existing : out) {
            if (ScbAsciiIcmp(existing.c_str(), val) == 0) {
                return;
            }
        }
        out.emplace_back(val);
    }

    std::string BuildConfigSignature() const
    {
        std::string sig;
        sig.reserve(512);
        const char *cvars[] = {
            "fs_pak_manifest_hash",
            "fs_game",
            "fs_basegame",
            "com_basegame",
            "fs_homeconfigpath",
            "fs_homedatapath",
            "fs_homestatepath",
            "fs_basepath",
#ifdef __APPLE__
            "fs_apppath",
#endif
            "fs_steampath",
            "fs_gogpath",
            "fs_microsoftstorepath",
        };
        for (const char *name : cvars) {
            sig.append(ScbGetCvarString(name));
            sig.push_back('\x1f');
        }
        return sig;
    }

    void EnsureInitialized()
    {
        const std::string sig = BuildConfigSignature();
        if (m_initialized && sig == m_configSig) {
            return;
        }

        m_initialized = true;
        m_configSig   = sig;
        m_roots.clear();

        // Exact VFS priority order: fs_game -> fs_basegame -> com_basegame
        std::vector<std::string> gameDirs;
        gameDirs.reserve(4);
        AddUniquePath(gameDirs, ScbGetCvarString("fs_game"));
        AddUniquePath(gameDirs, ScbGetCvarString("fs_basegame"));
        AddUniquePath(gameDirs, ScbGetCvarString("com_basegame"));
        if (gi.GameDir) {
            AddUniquePath(gameDirs, gi.GameDir());
        }

        std::vector<std::string> baseRoots;
        baseRoots.reserve(8);
        AddUniquePath(baseRoots, ScbGetCvarString("fs_homeconfigpath"));
        AddUniquePath(baseRoots, ScbGetCvarString("fs_homedatapath"));
        AddUniquePath(baseRoots, ScbGetCvarString("fs_homestatepath"));
        AddUniquePath(baseRoots, ScbGetCvarString("fs_basepath"));
#ifdef __APPLE__
        AddUniquePath(baseRoots, ScbGetCvarString("fs_apppath"));
#endif
        AddUniquePath(baseRoots, ScbGetCvarString("fs_steampath"));
        AddUniquePath(baseRoots, ScbGetCvarString("fs_gogpath"));
        AddUniquePath(baseRoots, ScbGetCvarString("fs_microsoftstorepath"));

        std::vector<std::string> combined;
        combined.reserve(gameDirs.size() * baseRoots.size());
        for (const std::string& gdir : gameDirs) {
            for (const std::string& broot : baseRoots) {
                const std::string candidate = ScbJoinOsPath(broot, gdir);
                bool              dup       = false;
                for (const std::string& existing : combined) {
                    if (ScbAsciiIcmp(existing.c_str(), candidate.c_str()) == 0) {
                        dup = true;
                        break;
                    }
                }
                if (!dup && ScbIsDirectory(candidate)) {
                    combined.push_back(candidate);
                    ScbSearchRoot sr;
                    sr.osPath = candidate;
                    m_roots.push_back(std::move(sr));
                }
            }
        }
    }

    static std::string ToLowerCopy(const char *s)
    {
        std::string out;
        if (!s) {
            return out;
        }
        out.reserve(std::strlen(s));
        for (const char *p = s; *p; ++p) {
            out.push_back(ScbAsciiLower(*p));
        }
        return out;
    }

    const ScbCachedDirListing& GetOrScanDir(ScbSearchRoot& root, const std::string& relDir, const std::string& osDir)
    {
        const auto existing = root.dirs.find(relDir);
        if (existing != root.dirs.end()) {
            return existing->second;
        }

        ScbCachedDirListing& listing = root.dirs[relDir];
        listing.osPath               = osDir;
        listing.exists               = false;
        listing.scanOk               = false;

#ifdef _WIN32
        const std::string     pattern = ScbJoinOsPath(osDir, "*");
        struct __finddata64_t fd;
        const intptr_t        hFind = _findfirst64(pattern.c_str(), &fd);
        if (hFind == -1) {
            if (errno == ENOENT || errno == EINVAL) {
                listing.exists = false;
                listing.scanOk = true;
            }
            return listing;
        }
        listing.exists = true;
        do {
            const char *name = fd.name;
            if (name[0] == '.' && (name[1] == '\0' || (name[1] == '.' && name[2] == '\0'))) {
                continue;
            }
            const std::string lowerName = ToLowerCopy(name);
            auto              ins       = listing.entries.find(lowerName);
            if (ins != listing.entries.end()) {
                ins->second.ambiguous = true;
            } else {
                ScbCachedDirEntry entry;
                entry.actualName = name;
                entry.isDir      = (fd.attrib & _A_SUBDIR) != 0;
                listing.entries.emplace(lowerName, std::move(entry));
            }
        } while (_findnext64(hFind, &fd) == 0);
        _findclose(hFind);
        listing.scanOk = true;
#else
        DIR *dir = opendir(osDir.c_str());
        if (!dir) {
            if (errno == ENOENT || errno == ENOTDIR) {
                listing.exists = false;
                listing.scanOk = true;
            }
            return listing;
        }
        listing.exists = true;
        while (const struct dirent *ent = readdir(dir)) {
            const char *name = ent->d_name;
            if (name[0] == '.' && (name[1] == '\0' || (name[1] == '.' && name[2] == '\0'))) {
                continue;
            }

            bool isDir = false;
#    if defined(_DIRENT_HAVE_D_TYPE) || defined(__APPLE__) || defined(__linux__) || defined(__FreeBSD__) \
        || defined(__NetBSD__) || defined(__OpenBSD__)
            if (ent->d_type == DT_DIR) {
                isDir = true;
            } else if (ent->d_type == DT_REG) {
                isDir = false;
            } else {
                const std::string fullPath = ScbJoinOsPath(osDir, name);
                struct stat       st;
                if (stat(fullPath.c_str(), &st) != 0) {
                    continue;
                }
                isDir = S_ISDIR(st.st_mode);
            }
#    else
            const std::string fullPath = ScbJoinOsPath(osDir, name);
            struct stat       st;
            if (stat(fullPath.c_str(), &st) != 0) {
                continue;
            }
            isDir = S_ISDIR(st.st_mode);
#    endif

            const std::string lowerName = ToLowerCopy(name);
            auto              ins       = listing.entries.find(lowerName);
            if (ins != listing.entries.end()) {
                ins->second.ambiguous = true;
            } else {
                ScbCachedDirEntry entry;
                entry.actualName = name;
                entry.isDir      = isDir;
                listing.entries.emplace(lowerName, std::move(entry));
            }
        }
        closedir(dir);
        listing.scanOk = true;
#endif
        return listing;
    }

    bool                       m_initialized = false;
    std::string                m_configSig;
    std::vector<ScbSearchRoot> m_roots;
};

static ScbLooseOverrideIndex s_looseIndex;

// ============================================================================
// String Table Builder & Bytecode Relocation Analyzer
// ============================================================================

class ScbStringTableBuilder
{
public:
    bool Intern(const_str cs, uint32_t& outIdx)
    {
        if (cs == STRING_NULL || cs > Director.StringDict.size()) {
            return false;
        }
        const auto it = m_globalToLocal.find(cs);
        if (it != m_globalToLocal.end()) {
            outIdx = it->second;
            return true;
        }

        const str&  s   = Director.GetString(cs);
        const char *raw = s.c_str();
        if (!raw) {
            return false;
        }
        const size_t len = static_cast<size_t>(s.length());
        if (std::strlen(raw) != len) {
            return false;
        }
        if (m_blob.size() + len + 1 > kScbMaxFileBytes) {
            return false;
        }

        const uint32_t idx = static_cast<uint32_t>(m_entries.size());
        ScbStringEntry entry;
        entry.offset = static_cast<uint32_t>(m_blob.size());
        entry.length = static_cast<uint32_t>(len);

        m_entries.push_back(entry);
        if (len > 0) {
            m_blob.insert(m_blob.end(), raw, raw + len);
        }
        m_blob.push_back('\0');
        m_globalToLocal.emplace(cs, idx);

        outIdx = idx;
        return true;
    }

    bool InternNullable(const_str cs, uint32_t& outIdx)
    {
        if (cs == STRING_NULL) {
            outIdx = kScbNullStringIndex;
            return true;
        }
        return Intern(cs, outIdx);
    }

    const std::vector<ScbStringEntry>& Entries() const { return m_entries; }
    const std::vector<char>&           Blob() const { return m_blob; }

private:
    std::unordered_map<const_str, uint32_t> m_globalToLocal;
    std::vector<ScbStringEntry>             m_entries;
    std::vector<char>                       m_blob;
};

static bool ScbAnalyzeAndStripBytecode(
    const unsigned char                                 *prog,
    size_t                                               progLength,
    const std::unordered_map<const StateScript *, uint32_t>& switchPtrToIdx,
    ScbStringTableBuilder&                               strTable,
    std::vector<uint8_t>&                                outProgCopy,
    std::vector<ScbRelocEntry>&                          outStrRelocs,
    std::vector<ScbRelocEntry>&                          outSwitchRelocs
)
{
    outProgCopy.clear();
    outStrRelocs.clear();
    outSwitchRelocs.clear();

    if (progLength == 0) {
        return prog == NULL;
    }
    if (!prog || progLength > kScbMaxFileBytes) {
        return false;
    }

    outProgCopy.assign(prog, prog + progLength);
    const unsigned int maxEventNum = Event::commandList.size();

    size_t pos = 0;
    while (pos < progLength) {
        const uint8_t op = prog[pos];
        size_t        instLen = 0;

        switch (op) {
        case OP_DONE:
            // OpcodeInfo[OP_DONE].opcodelength is 0, but EmitEof writes 1 byte.
            instLen = 1;
            break;

        case OP_BOOL_JUMP_FALSE4:
        case OP_BOOL_JUMP_TRUE4:
        case OP_VAR_JUMP_FALSE4:
        case OP_VAR_JUMP_TRUE4:
        case OP_BOOL_LOGICAL_AND:
        case OP_BOOL_LOGICAL_OR:
        case OP_VAR_LOGICAL_AND:
        case OP_VAR_LOGICAL_OR:
        case OP_JUMP4:
            {
                instLen = 1 + sizeof(op_offset_t);
                if (pos + instLen > progLength) {
                    return false;
                }
                op_offset_t relOfs = 0;
                std::memcpy(&relOfs, prog + pos + 1, sizeof(relOfs));
                if (static_cast<uint64_t>(pos) + instLen + relOfs > progLength) {
                    return false;
                }
                break;
            }

        case OP_JUMP_BACK4:
            {
                instLen = 1 + sizeof(op_offset_t);
                if (pos + instLen > progLength) {
                    return false;
                }
                op_offset_t backOfs = 0;
                std::memcpy(&backOfs, prog + pos + 1, sizeof(backOfs));
                if (backOfs > pos + 1) {
                    return false;
                }
                break;
            }

        case OP_STORE_INT0:
        case OP_BOOL_STORE_FALSE:
        case OP_BOOL_STORE_TRUE:
        case OP_CALC_VECTOR:
        case OP_STORE_NULL:
        case OP_STORE_NIL:
        case OP_LOAD_ARRAY_VAR:
        case OP_STORE_ARRAY_REF:
        case OP_MARK_STACK_POS:
        case OP_STORE_PARAM:
        case OP_RESTORE_STACK_POS:
        case OP_STORE_ARRAY:
        case OP_STORE_GAME:
        case OP_STORE_LEVEL:
        case OP_STORE_LOCAL:
        case OP_STORE_PARM:
        case OP_STORE_SELF:
        case OP_STORE_GROUP:
        case OP_STORE_OWNER:
        case OP_BIN_BITWISE_AND:
        case OP_BIN_BITWISE_OR:
        case OP_BIN_BITWISE_EXCL_OR:
        case OP_BIN_EQUALITY:
        case OP_BIN_INEQUALITY:
        case OP_BIN_LESS_THAN:
        case OP_BIN_GREATER_THAN:
        case OP_BIN_LESS_THAN_OR_EQUAL:
        case OP_BIN_GREATER_THAN_OR_EQUAL:
        case OP_BIN_PLUS:
        case OP_BIN_MINUS:
        case OP_BIN_MULTIPLY:
        case OP_BIN_DIVIDE:
        case OP_BIN_PERCENTAGE:
        case OP_UN_MINUS:
        case OP_UN_COMPLEMENT:
        case OP_UN_TARGETNAME:
        case OP_BOOL_UN_NOT:
        case OP_VAR_UN_NOT:
        case OP_UN_CAST_BOOLEAN:
        case OP_UN_INC:
        case OP_UN_DEC:
        case OP_UN_SIZE:
        case OP_NOP:
        case OP_BIN_SHIFT_LEFT:
        case OP_BIN_SHIFT_RIGHT:
            instLen = 1;
            break;

        case OP_STORE_INT1:
            instLen = 1 + sizeof(char);
            break;

        case OP_STORE_INT2:
            instLen = 1 + sizeof(short);
            break;

        case OP_STORE_INT3:
            instLen = 1 + sizeof(short3);
            break;

        case OP_STORE_INT4:
            instLen = 1 + sizeof(int);
            break;

        case OP_STORE_FLOAT:
            instLen = 1 + sizeof(float);
            break;

        case OP_STORE_VECTOR:
            instLen = 1 + sizeof(Vector);
            break;

        case OP_LOAD_CONST_ARRAY1:
            instLen = 1 + sizeof(op_arrayParmNum_t);
            break;

        case OP_EXEC_CMD0:
        case OP_EXEC_CMD1:
        case OP_EXEC_CMD2:
        case OP_EXEC_CMD3:
        case OP_EXEC_CMD4:
        case OP_EXEC_CMD5:
        case OP_EXEC_CMD_METHOD0:
        case OP_EXEC_CMD_METHOD1:
        case OP_EXEC_CMD_METHOD2:
        case OP_EXEC_CMD_METHOD3:
        case OP_EXEC_CMD_METHOD4:
        case OP_EXEC_CMD_METHOD5:
        case OP_EXEC_METHOD0:
        case OP_EXEC_METHOD1:
        case OP_EXEC_METHOD2:
        case OP_EXEC_METHOD3:
        case OP_EXEC_METHOD4:
        case OP_EXEC_METHOD5:
            {
                instLen = 1 + sizeof(op_ev_t);
                if (pos + instLen > progLength) {
                    return false;
                }
                op_ev_t evNum = 0;
                std::memcpy(&evNum, prog + pos + 1, sizeof(evNum));
                if (evNum == 0 || evNum > maxEventNum) {
                    return false;
                }
                break;
            }

        case OP_EXEC_CMD_COUNT1:
        case OP_EXEC_CMD_METHOD_COUNT1:
        case OP_EXEC_METHOD_COUNT1:
            {
                instLen = 1 + sizeof(op_parmNum_t) + sizeof(op_ev_t);
                if (pos + instLen > progLength) {
                    return false;
                }
                op_ev_t evNum = 0;
                std::memcpy(&evNum, prog + pos + 1 + sizeof(op_parmNum_t), sizeof(evNum));
                if (evNum == 0 || evNum > maxEventNum) {
                    return false;
                }
                break;
            }

        case OP_STORE_STRING:
        case OP_LOAD_GAME_VAR:
        case OP_LOAD_LEVEL_VAR:
        case OP_LOAD_LOCAL_VAR:
        case OP_LOAD_PARM_VAR:
        case OP_LOAD_SELF_VAR:
        case OP_LOAD_GROUP_VAR:
        case OP_LOAD_OWNER_VAR:
        case OP_LOAD_FIELD_VAR:
        case OP_STORE_FIELD_REF:
        case OP_LOAD_STORE_GAME_VAR:
        case OP_LOAD_STORE_LEVEL_VAR:
        case OP_LOAD_STORE_LOCAL_VAR:
        case OP_LOAD_STORE_PARM_VAR:
        case OP_LOAD_STORE_SELF_VAR:
        case OP_LOAD_STORE_GROUP_VAR:
        case OP_LOAD_STORE_OWNER_VAR:
        case OP_STORE_GAME_VAR:
        case OP_STORE_LEVEL_VAR:
        case OP_STORE_LOCAL_VAR:
        case OP_STORE_PARM_VAR:
        case OP_STORE_SELF_VAR:
        case OP_STORE_GROUP_VAR:
        case OP_STORE_OWNER_VAR:
        case OP_STORE_FIELD:
            {
                instLen = 1 + sizeof(op_name_t);
                if (pos + instLen > progLength) {
                    return false;
                }
                const_str cs = STRING_NULL;
                std::memcpy(&cs, prog + pos + 1, sizeof(const_str));
                uint32_t localStrIdx = 0;
                if (!strTable.Intern(cs, localStrIdx)) {
                    return false;
                }
                ScbRelocEntry reloc;
                reloc.prog_offset = static_cast<uint32_t>(pos + 1);
                reloc.target_idx  = localStrIdx;
                outStrRelocs.push_back(reloc);
                std::memset(outProgCopy.data() + pos + 1, 0, sizeof(const_str));
                break;
            }

        case OP_SWITCH:
            {
                instLen = 1 + sizeof(StateScript *);
                if (pos + instLen > progLength) {
                    return false;
                }
                StateScript *swPtr = nullptr;
                std::memcpy(&swPtr, prog + pos + 1, sizeof(StateScript *));
                const auto it = switchPtrToIdx.find(swPtr);
                if (it == switchPtrToIdx.end()) {
                    return false;
                }
                ScbRelocEntry reloc;
                reloc.prog_offset = static_cast<uint32_t>(pos + 1);
                reloc.target_idx  = it->second;
                outSwitchRelocs.push_back(reloc);
                std::memset(outProgCopy.data() + pos + 1, 0, sizeof(StateScript *));
                break;
            }

        case OP_BOOL_TO_VAR:
        case OP_FUNC:
        case OP_END:
        case OP_RETURN:
        default:
            // Safety bailout: unsupported, dead, or unknown opcode
            return false;
        }

        if (instLen == 0 || pos + instLen > progLength) {
            return false;
        }
        pos += instLen;
    }

    return pos == progLength;
}

static bool ScbSerializeStateScriptLabels(
    con_set<const_str, script_label_t>& labelList,
    const unsigned char                *progBuffer,
    size_t                              progLength,
    ScbStringTableBuilder&              strTable,
    std::vector<ScbLabelEntry>&         outLabels
)
{
    const size_t startIdx = outLabels.size();

    con_set_enum<const_str, script_label_t>         en(labelList);
    con_set_enum<const_str, script_label_t>::Entry *entry;
    for (entry = en.NextElement(); entry != NULL; entry = en.NextElement()) {
        const script_label_t& lbl = entry->value;
        if (!progBuffer || lbl.codepos < progBuffer || lbl.codepos > progBuffer + progLength) {
            return false;
        }

        ScbLabelEntry rec;
        if (!strTable.InternNullable(entry->GetKey(), rec.map_key_str_idx)) {
            return false;
        }
        if (!strTable.InternNullable(lbl.key, rec.value_key_str_idx)) {
            return false;
        }
        rec.code_offset = static_cast<uint32_t>(lbl.codepos - progBuffer);
        rec.flags       = lbl.isprivate ? 1u : 0u;
        outLabels.push_back(rec);
    }

    std::sort(
        outLabels.begin() + static_cast<std::ptrdiff_t>(startIdx),
        outLabels.end(),
        [](const ScbLabelEntry& a, const ScbLabelEntry& b) {
            if (a.code_offset != b.code_offset) {
                return a.code_offset < b.code_offset;
            }
            if (a.map_key_str_idx != b.map_key_str_idx) {
                return a.map_key_str_idx < b.map_key_str_idx;
            }
            return a.value_key_str_idx < b.value_key_str_idx;
        }
    );

    return true;
}

static bool ScbValidateHeaderAndPayload(
    const uint8_t     *bytes,
    size_t             fileSize,
    const std::string& canonicalPath,
    uint64_t           expectedSchemaHash,
    uint64_t           expectedPathHash,
    ScbKeyMode         expectedMode,
    uint64_t           expectedPakLo,
    uint64_t           expectedPakHi,
    uint32_t           expectedLooseCount,
    uint64_t           expectedLooseStampHash,
    uint32_t           expectedSourceLen,
    uint64_t           expectedContentFnv1a,
    uint32_t           expectedContentCrc32,
    ScbHeader&         outHdr
)
{
    if (!bytes || fileSize < sizeof(ScbHeader) || fileSize > kScbMaxFileBytes) {
        return false;
    }

    std::memcpy(&outHdr, bytes, sizeof(ScbHeader));

    if (std::memcmp(outHdr.magic, kScbMagic, sizeof(kScbMagic)) != 0) {
        return false;
    }
    if (outHdr.version != kScbFormatVersion || outHdr.endian_marker != kScbEndianMarker) {
        return false;
    }
    if (outHdr.ptr_size != static_cast<uint8_t>(sizeof(void *))
        || outHdr.ev_size != static_cast<uint8_t>(sizeof(op_ev_t))
        || outHdr.const_str_size != static_cast<uint8_t>(sizeof(const_str))) {
        return false;
    }
    if (outHdr.flags != 0u || outHdr.total_size != fileSize) {
        return false;
    }
    if (expectedSchemaHash == 0 || outHdr.event_def_schema_hash != expectedSchemaHash) {
        return false;
    }
    if (outHdr.canonical_path_hash != expectedPathHash) {
        return false;
    }

    if (expectedMode == kScbKeyModePakManifest) {
        if (outHdr.key_mode != kScbKeyModePakManifest) {
            return false;
        }
        if (outHdr.pak_manifest_hash_lo != expectedPakLo || outHdr.pak_manifest_hash_hi != expectedPakHi) {
            return false;
        }
        if (outHdr.loose_file_count != expectedLooseCount || outHdr.loose_stamp_hash != expectedLooseStampHash) {
            return false;
        }
    } else {
        if (outHdr.key_mode != kScbKeyModeContentHash && outHdr.key_mode != kScbKeyModePakManifest) {
            return false;
        }
        if (outHdr.source_length != expectedSourceLen || outHdr.content_fnv1a64 != expectedContentFnv1a
            || outHdr.content_crc32 != expectedContentCrc32) {
            return false;
        }
    }

    // Verify full payload IEEE CRC32
    const uint32_t payloadCrc = ScbComputeCrc32(bytes + sizeof(ScbHeader), fileSize - sizeof(ScbHeader));
    if (payloadCrc != outHdr.payload_crc32) {
        return false;
    }

    auto rangeValid = [fileSize](uint32_t off, uint64_t count, size_t elemSize, bool aligned4) -> bool {
        if (aligned4 && (off & 3u) != 0) {
            return false;
        }
        if (off < sizeof(ScbHeader) || off > fileSize) {
            return false;
        }
        if (count > (static_cast<uint64_t>(fileSize - off) / elemSize)) {
            return false;
        }
        return true;
    };

    if (outHdr.canonical_path_length != canonicalPath.size()) {
        return false;
    }
    if (!rangeValid(outHdr.canonical_path_offset, static_cast<uint64_t>(outHdr.canonical_path_length) + 1u, 1, false)) {
        return false;
    }
    if (std::memcmp(bytes + outHdr.canonical_path_offset, canonicalPath.data(), canonicalPath.size()) != 0
        || bytes[outHdr.canonical_path_offset + canonicalPath.size()] != '\0') {
        return false;
    }

    if (!rangeValid(outHdr.prog_offset, outHdr.prog_length, 1, false)) {
        return false;
    }
    if (!rangeValid(outHdr.string_table_offset, outHdr.string_table_count, sizeof(ScbStringEntry), true)) {
        return false;
    }
    if (!rangeValid(outHdr.string_blob_offset, outHdr.string_blob_size, 1, false)) {
        return false;
    }
    if (!rangeValid(outHdr.str_reloc_offset, outHdr.str_reloc_count, sizeof(ScbRelocEntry), true)) {
        return false;
    }
    if (!rangeValid(outHdr.switch_reloc_offset, outHdr.switch_reloc_count, sizeof(ScbRelocEntry), true)) {
        return false;
    }
    if (!rangeValid(outHdr.main_labels_offset, outHdr.main_label_count, sizeof(ScbLabelEntry), true)) {
        return false;
    }
    if (!rangeValid(outHdr.switch_tables_offset, outHdr.switch_table_count, sizeof(ScbStateTableDesc), true)) {
        return false;
    }
    if (!rangeValid(outHdr.catch_blocks_offset, outHdr.catch_block_count, sizeof(ScbCatchBlockDesc), true)) {
        return false;
    }
    if (!rangeValid(outHdr.aux_labels_offset, outHdr.aux_label_count, sizeof(ScbLabelEntry), true)) {
        return false;
    }
    if (!rangeValid(outHdr.prog_to_source_offset, outHdr.prog_to_source_count, sizeof(ScbProgSourceEntry), true)) {
        return false;
    }

    if (outHdr.prog_length == 0) {
        if (outHdr.str_reloc_count != 0 || outHdr.switch_reloc_count != 0 || outHdr.main_label_count != 0
            || outHdr.switch_table_count != 0 || outHdr.catch_block_count != 0 || outHdr.aux_label_count != 0
            || outHdr.prog_to_source_count != 0) {
            return false;
        }
        return true;
    }

    // Validate string table entries
    const char *strBlob = reinterpret_cast<const char *>(bytes + outHdr.string_blob_offset);
    for (uint32_t i = 0; i < outHdr.string_table_count; ++i) {
        ScbStringEntry se;
        std::memcpy(&se, bytes + outHdr.string_table_offset + static_cast<size_t>(i) * sizeof(ScbStringEntry), sizeof(se));
        if (static_cast<uint64_t>(se.offset) + se.length >= outHdr.string_blob_size) {
            return false;
        }
        if (strBlob[se.offset + se.length] != '\0') {
            return false;
        }
    }

    // Validate const_str relocations
    for (uint32_t i = 0; i < outHdr.str_reloc_count; ++i) {
        ScbRelocEntry rel;
        std::memcpy(&rel, bytes + outHdr.str_reloc_offset + static_cast<size_t>(i) * sizeof(ScbRelocEntry), sizeof(rel));
        if (rel.target_idx >= outHdr.string_table_count) {
            return false;
        }
        if (static_cast<uint64_t>(rel.prog_offset) + sizeof(const_str) > outHdr.prog_length) {
            return false;
        }
    }

    // Validate OP_SWITCH StateScript* relocations
    for (uint32_t i = 0; i < outHdr.switch_reloc_count; ++i) {
        ScbRelocEntry rel;
        std::memcpy(
            &rel, bytes + outHdr.switch_reloc_offset + static_cast<size_t>(i) * sizeof(ScbRelocEntry), sizeof(rel)
        );
        if (rel.target_idx >= outHdr.switch_table_count) {
            return false;
        }
        if (static_cast<uint64_t>(rel.prog_offset) + sizeof(StateScript *) > outHdr.prog_length) {
            return false;
        }
    }

    auto validateLabel = [&outHdr](const ScbLabelEntry& lbl) -> bool {
        if (lbl.map_key_str_idx != kScbNullStringIndex && lbl.map_key_str_idx >= outHdr.string_table_count) {
            return false;
        }
        if (lbl.value_key_str_idx != kScbNullStringIndex && lbl.value_key_str_idx >= outHdr.string_table_count) {
            return false;
        }
        if (lbl.code_offset > outHdr.prog_length) {
            return false;
        }
        if ((lbl.flags & ~1u) != 0u) {
            return false;
        }
        return true;
    };

    for (uint32_t i = 0; i < outHdr.main_label_count; ++i) {
        ScbLabelEntry lbl;
        std::memcpy(&lbl, bytes + outHdr.main_labels_offset + static_cast<size_t>(i) * sizeof(ScbLabelEntry), sizeof(lbl));
        if (!validateLabel(lbl)) {
            return false;
        }
    }

    for (uint32_t i = 0; i < outHdr.aux_label_count; ++i) {
        ScbLabelEntry lbl;
        std::memcpy(&lbl, bytes + outHdr.aux_labels_offset + static_cast<size_t>(i) * sizeof(ScbLabelEntry), sizeof(lbl));
        if (!validateLabel(lbl)) {
            return false;
        }
    }

    for (uint32_t i = 0; i < outHdr.switch_table_count; ++i) {
        ScbStateTableDesc desc;
        std::memcpy(
            &desc, bytes + outHdr.switch_tables_offset + static_cast<size_t>(i) * sizeof(ScbStateTableDesc), sizeof(desc)
        );
        if (static_cast<uint64_t>(desc.first_label) + desc.label_count > outHdr.aux_label_count) {
            return false;
        }
    }

    for (uint32_t i = 0; i < outHdr.catch_block_count; ++i) {
        ScbCatchBlockDesc desc;
        std::memcpy(
            &desc, bytes + outHdr.catch_blocks_offset + static_cast<size_t>(i) * sizeof(ScbCatchBlockDesc), sizeof(desc)
        );
        if (desc.try_start_offset > desc.try_end_offset || desc.try_end_offset > outHdr.prog_length) {
            return false;
        }
        if (static_cast<uint64_t>(desc.first_label) + desc.label_count > outHdr.aux_label_count) {
            return false;
        }
    }

    // Validate strictly sorted prog_to_source entries
    uint32_t prevCodeOfs = 0;
    for (uint32_t i = 0; i < outHdr.prog_to_source_count; ++i) {
        ScbProgSourceEntry ps;
        std::memcpy(
            &ps, bytes + outHdr.prog_to_source_offset + static_cast<size_t>(i) * sizeof(ScbProgSourceEntry), sizeof(ps)
        );
        if (ps.code_offset >= outHdr.prog_length) {
            return false;
        }
        if (i > 0 && ps.code_offset <= prevCodeOfs) {
            return false;
        }
        prevCodeOfs = ps.code_offset;
    }

    return true;
}

static bool ScbHydrateGameScript(GameScript *scr, const uint8_t *bytes, const ScbHeader& hdr)
{
    static std::vector<const_str>     s_localToGlobal;
    static std::vector<StateScript *> s_switchPtrs;

    if (hdr.prog_length == 0) {
        scr->Close();
        scr->m_State.ClearLabels();
        scr->m_State.m_Parent       = scr;
        scr->m_ProgBuffer           = NULL;
        scr->m_ProgLength           = 0;
        scr->m_ProgToSource         = NULL;
        scr->m_CompactProgBase      = NULL;
        scr->m_CompactProgToSource.clear();
        scr->m_SourceBuffer         = NULL;
        scr->m_SourceLength         = 0;
        scr->m_bLazySourceAttempted = false;
        scr->m_bPrecompiled         = false;
        scr->m_bCacheEligible       = true;
        scr->requiredStackSize      = hdr.required_stack_size;
        scr->successCompile         = true;
        return true;
    }

    unsigned char *progBuf = static_cast<unsigned char *>(gi.Malloc(hdr.prog_length));
    if (!progBuf) {
        return false;
    }
    std::memcpy(progBuf, bytes + hdr.prog_offset, hdr.prog_length);

    scr->Close();
    scr->m_State.ClearLabels();
    scr->m_State.m_Parent = scr;

    // 1. Intern local string table once into Director.StringDict
    s_localToGlobal.resize(hdr.string_table_count);
    const char *strBlob = reinterpret_cast<const char *>(bytes + hdr.string_blob_offset);
    for (uint32_t i = 0; i < hdr.string_table_count; ++i) {
        ScbStringEntry se;
        std::memcpy(&se, bytes + hdr.string_table_offset + static_cast<size_t>(i) * sizeof(ScbStringEntry), sizeof(se));
        s_localToGlobal[i] = Director.AddString(strBlob + se.offset);
    }

    // 2. Patch all const_str immediates in m_ProgBuffer
    for (uint32_t i = 0; i < hdr.str_reloc_count; ++i) {
        ScbRelocEntry rel;
        std::memcpy(&rel, bytes + hdr.str_reloc_offset + static_cast<size_t>(i) * sizeof(ScbRelocEntry), sizeof(rel));
        const const_str globalCs = s_localToGlobal[rel.target_idx];
        std::memcpy(progBuf + rel.prog_offset, &globalCs, sizeof(const_str));
    }

    auto resolveNullable = [](uint32_t strIdx) -> const_str {
        return (strIdx == kScbNullStringIndex) ? STRING_NULL : s_localToGlobal[strIdx];
    };

    // 3. Allocate all switch StateScripts identically to CreateSwitchStateScript() and patch OP_SWITCH immediates
    s_switchPtrs.resize(hdr.switch_table_count);
    for (uint32_t i = 0; i < hdr.switch_table_count; ++i) {
        StateScript *sw = scr->CreateSwitchStateScript();
        s_switchPtrs[i] = sw;

        ScbStateTableDesc desc;
        std::memcpy(
            &desc, bytes + hdr.switch_tables_offset + static_cast<size_t>(i) * sizeof(ScbStateTableDesc), sizeof(desc)
        );
        sw->ReserveLabels(desc.label_count);
        for (uint32_t j = 0; j < desc.label_count; ++j) {
            ScbLabelEntry lbl;
            std::memcpy(
                &lbl,
                bytes + hdr.aux_labels_offset + static_cast<size_t>(desc.first_label + j) * sizeof(ScbLabelEntry),
                sizeof(lbl)
            );
            sw->AddLabelRaw(
                resolveNullable(lbl.map_key_str_idx),
                resolveNullable(lbl.value_key_str_idx),
                progBuf + lbl.code_offset,
                (lbl.flags & 1u) != 0u
            );
        }
    }

    for (uint32_t i = 0; i < hdr.switch_reloc_count; ++i) {
        ScbRelocEntry rel;
        std::memcpy(
            &rel, bytes + hdr.switch_reloc_offset + static_cast<size_t>(i) * sizeof(ScbRelocEntry), sizeof(rel)
        );
        StateScript *swPtr = s_switchPtrs[rel.target_idx];
        std::memcpy(progBuf + rel.prog_offset, &swPtr, sizeof(StateScript *));
    }

    // 4. Populate main StateScript (m_State)
    scr->m_State.ClearLabels();
    scr->m_State.m_Parent = scr;
    scr->m_State.ReserveLabels(hdr.main_label_count);
    for (uint32_t i = 0; i < hdr.main_label_count; ++i) {
        ScbLabelEntry lbl;
        std::memcpy(&lbl, bytes + hdr.main_labels_offset + static_cast<size_t>(i) * sizeof(ScbLabelEntry), sizeof(lbl));
        scr->m_State.AddLabelRaw(
            resolveNullable(lbl.map_key_str_idx),
            resolveNullable(lbl.value_key_str_idx),
            progBuf + lbl.code_offset,
            (lbl.flags & 1u) != 0u
        );
    }

    // 5. Populate CatchBlocks
    for (uint32_t i = 0; i < hdr.catch_block_count; ++i) {
        ScbCatchBlockDesc desc;
        std::memcpy(
            &desc, bytes + hdr.catch_blocks_offset + static_cast<size_t>(i) * sizeof(ScbCatchBlockDesc), sizeof(desc)
        );
        StateScript *catchState =
            scr->CreateCatchStateScript(progBuf + desc.try_start_offset, progBuf + desc.try_end_offset);
        catchState->ReserveLabels(desc.label_count);
        for (uint32_t j = 0; j < desc.label_count; ++j) {
            ScbLabelEntry lbl;
            std::memcpy(
                &lbl,
                bytes + hdr.aux_labels_offset + static_cast<size_t>(desc.first_label + j) * sizeof(ScbLabelEntry),
                sizeof(lbl)
            );
            catchState->AddLabelRaw(
                resolveNullable(lbl.map_key_str_idx),
                resolveNullable(lbl.value_key_str_idx),
                progBuf + lbl.code_offset,
                (lbl.flags & 1u) != 0u
            );
        }
    }

    // 6. Populate compact sorted prog_to_source table (leaves m_SourceBuffer = NULL for lazy VFS load)
    scr->m_ProgToSource    = NULL;
    scr->m_CompactProgBase = progBuf;
    scr->m_CompactProgToSource.resize(hdr.prog_to_source_count);
    if (hdr.prog_to_source_count > 0) {
        std::memcpy(
            scr->m_CompactProgToSource.data(),
            bytes + hdr.prog_to_source_offset,
            static_cast<size_t>(hdr.prog_to_source_count) * sizeof(prog_source_entry_t)
        );
    }

    scr->m_ProgBuffer           = progBuf;
    scr->m_ProgLength           = hdr.prog_length;
    scr->m_SourceBuffer         = NULL;
    scr->m_SourceLength         = 0;
    scr->m_bLazySourceAttempted = false;
    scr->m_bPrecompiled         = false;
    scr->m_bCacheEligible       = true;
    scr->requiredStackSize      = hdr.required_stack_size;
    scr->successCompile         = true;
    return true;
}

} // namespace

uint64_t GameScript::GetEventDefSchemaHash()
{
    if (!Listener::EventSystemStarted) {
        return 0;
    }
    if (!s_eventDefSchemaHashValid) {
        s_eventDefSchemaHash      = ScbComputeEventDefSchemaHash();
        s_eventDefSchemaHashValid = (s_eventDefSchemaHash != 0);
    }
    return s_eventDefSchemaHash;
}

void GameScript::InvalidateEventDefSchemaHash()
{
    s_eventDefSchemaHashValid = false;
    s_eventDefSchemaHash      = 0;
}

void GameScript::ResetDiskCacheSession()
{
    s_looseIndex.Reset();
}

bool GameScript::LoadFromDiskCache(const char *canonicalPath, bool& outManifestFastPath)
{
    outManifestFastPath = false;

    if (!ScbIsAssetCacheEnabled()) {
        return false;
    }

    const uint64_t schemaHash = GetEventDefSchemaHash();
    if (schemaHash == 0) {
        return false;
    }

    const char *pakManifest = ScbGetCvarString("fs_pak_manifest_hash");
    if (!pakManifest || !pakManifest[0]) {
        return false;
    }

    std::string normPath;
    if (!ScbNormalizeCanonicalPath(canonicalPath, normPath)) {
        return false;
    }

    uint32_t looseCount     = 0;
    uint64_t looseStampHash = 0;
    if (!s_looseIndex.Probe(normPath, looseCount, looseStampHash)) {
        return false;
    }

    outManifestFastPath = true;

    const uint64_t pathHash = ScbFnv1a64(normPath.data(), normPath.size());
    std::string    cacheDir;
    std::string    cachePath;
    if (!ScbResolveCachePath(pathHash, cacheDir, cachePath)) {
        return false;
    }

    ScbHash128 pakHash;
    pakHash.MixCStr(pakManifest);
    pakHash.Finalize();

    static std::vector<uint8_t> s_readScratch;
    alignas(8) uint8_t          stackBuf[kScbStackReadBytes];
    const uint8_t              *bytes    = nullptr;
    size_t                      fileSize = 0;

    if (!ScbReadFileBytes(cachePath, stackBuf, sizeof(stackBuf), s_readScratch, bytes, fileSize)) {
        return false;
    }

    ScbHeader hdr;
    if (!ScbValidateHeaderAndPayload(
            bytes,
            fileSize,
            normPath,
            schemaHash,
            pathHash,
            kScbKeyModePakManifest,
            pakHash.lo,
            pakHash.hi,
            looseCount,
            looseStampHash,
            0u,
            0ULL,
            0u,
            hdr
        )) {
        return false;
    }

    return ScbHydrateGameScript(this, bytes, hdr);
}

bool GameScript::LoadFromDiskCacheByContent(const char *canonicalPath, const void *sourceBuffer, size_t sourceLength)
{
    if (!ScbIsAssetCacheEnabled()) {
        return false;
    }
    if (sourceLength > UINT32_MAX || (sourceLength > 0 && !sourceBuffer)) {
        return false;
    }

    const uint64_t schemaHash = GetEventDefSchemaHash();
    if (schemaHash == 0) {
        return false;
    }

    std::string normPath;
    if (!ScbNormalizeCanonicalPath(canonicalPath, normPath)) {
        return false;
    }

    const uint64_t pathHash = ScbFnv1a64(normPath.data(), normPath.size());
    std::string    cacheDir;
    std::string    cachePath;
    if (!ScbResolveCachePath(pathHash, cacheDir, cachePath)) {
        return false;
    }

    static std::vector<uint8_t> s_readScratch;
    alignas(8) uint8_t          stackBuf[kScbStackReadBytes];
    const uint8_t              *bytes    = nullptr;
    size_t                      fileSize = 0;

    if (!ScbReadFileBytes(cachePath, stackBuf, sizeof(stackBuf), s_readScratch, bytes, fileSize)) {
        return false;
    }

    const auto    *srcBytes     = static_cast<const uint8_t *>(sourceBuffer);
    const uint64_t contentFnv1a = ScbFnv1a64(srcBytes, sourceLength);
    const uint32_t contentCrc32 = ScbComputeCrc32(srcBytes, sourceLength);

    ScbHeader hdr;
    if (!ScbValidateHeaderAndPayload(
            bytes,
            fileSize,
            normPath,
            schemaHash,
            pathHash,
            kScbKeyModeContentHash,
            0ULL,
            0ULL,
            0u,
            0ULL,
            static_cast<uint32_t>(sourceLength),
            contentFnv1a,
            contentCrc32,
            hdr
        )) {
        return false;
    }

    return ScbHydrateGameScript(this, bytes, hdr);
}

bool GameScript::SaveToDiskCache(const char *canonicalPath, const void *sourceBuffer, size_t sourceLength)
{
    if (!successCompile || !m_bCacheEligible || !ScbIsAssetCacheEnabled()) {
        return false;
    }
    if (sourceLength > UINT32_MAX || (sourceLength > 0 && !sourceBuffer)) {
        return false;
    }
    if (m_ProgLength > kScbMaxFileBytes) {
        return false;
    }

    const uint64_t schemaHash = GetEventDefSchemaHash();
    if (schemaHash == 0) {
        return false;
    }

    std::string normPath;
    if (!ScbNormalizeCanonicalPath(canonicalPath, normPath)) {
        return false;
    }

    const uint64_t pathHash = ScbFnv1a64(normPath.data(), normPath.size());
    std::string    cacheDir;
    std::string    cachePath;
    if (!ScbResolveCachePath(pathHash, cacheDir, cachePath)) {
        return false;
    }

    // Determine validation key mode
    const char *pakManifest    = ScbGetCvarString("fs_pak_manifest_hash");
    uint32_t    looseCount     = 0;
    uint64_t    looseStampHash = 0;
    ScbHash128  pakHash;
    ScbKeyMode  keyMode        = kScbKeyModeContentHash;

    if (pakManifest && pakManifest[0] && s_looseIndex.Probe(normPath, looseCount, looseStampHash)) {
        pakHash.MixCStr(pakManifest);
        pakHash.Finalize();
        keyMode = kScbKeyModePakManifest;
    } else {
        pakHash.lo     = 0ULL;
        pakHash.hi     = 0ULL;
        looseCount     = 0u;
        looseStampHash = 0ULL;
        keyMode        = kScbKeyModeContentHash;
    }

    // Map switch StateScript* -> 0-based index
    const int                                       numSwitches = m_StateScripts.NumObjects();
    std::unordered_map<const StateScript *, uint32_t> switchPtrToIdx;
    switchPtrToIdx.reserve(static_cast<size_t>(numSwitches));
    for (int i = 1; i <= numSwitches; ++i) {
        const StateScript *sw = m_StateScripts.ObjectAt(i);
        if (!sw) {
            return false;
        }
        switchPtrToIdx.emplace(sw, static_cast<uint32_t>(i - 1));
    }

    ScbStringTableBuilder      strTable;
    std::vector<uint8_t>       strippedProg;
    std::vector<ScbRelocEntry> strRelocs;
    std::vector<ScbRelocEntry> switchRelocs;

    if (!ScbAnalyzeAndStripBytecode(
            m_ProgBuffer, m_ProgLength, switchPtrToIdx, strTable, strippedProg, strRelocs, switchRelocs
        )) {
        return false;
    }

    // Serialize main StateScript labels
    std::vector<ScbLabelEntry> mainLabels;
    if (m_ProgLength > 0) {
        if (!ScbSerializeStateScriptLabels(m_State.label_list, m_ProgBuffer, m_ProgLength, strTable, mainLabels)) {
            return false;
        }
    }

    // Serialize switch StateScripts & CatchBlocks into shared auxLabels array
    std::vector<ScbStateTableDesc> switchTables;
    std::vector<ScbCatchBlockDesc> catchBlocks;
    std::vector<ScbLabelEntry>     auxLabels;

    if (m_ProgLength > 0) {
        switchTables.reserve(static_cast<size_t>(numSwitches));
        for (int i = 1; i <= numSwitches; ++i) {
            StateScript      *sw = m_StateScripts.ObjectAt(i);
            ScbStateTableDesc desc;
            desc.first_label = static_cast<uint32_t>(auxLabels.size());
            if (!ScbSerializeStateScriptLabels(sw->label_list, m_ProgBuffer, m_ProgLength, strTable, auxLabels)) {
                return false;
            }
            desc.label_count = static_cast<uint32_t>(auxLabels.size()) - desc.first_label;
            switchTables.push_back(desc);
        }

        const int numCatches = m_CatchBlocks.NumObjects();
        catchBlocks.reserve(static_cast<size_t>(numCatches));
        for (int i = 1; i <= numCatches; ++i) {
            CatchBlock *cb = m_CatchBlocks.ObjectAt(i);
            if (!cb || cb->m_TryStartCodePos < m_ProgBuffer || cb->m_TryEndCodePos < cb->m_TryStartCodePos
                || cb->m_TryEndCodePos > m_ProgBuffer + m_ProgLength) {
                return false;
            }
            ScbCatchBlockDesc desc;
            desc.try_start_offset = static_cast<uint32_t>(cb->m_TryStartCodePos - m_ProgBuffer);
            desc.try_end_offset   = static_cast<uint32_t>(cb->m_TryEndCodePos - m_ProgBuffer);
            desc.first_label      = static_cast<uint32_t>(auxLabels.size());
            if (!ScbSerializeStateScriptLabels(
                    cb->m_StateScript.label_list, m_ProgBuffer, m_ProgLength, strTable, auxLabels
                )) {
                return false;
            }
            desc.label_count = static_cast<uint32_t>(auxLabels.size()) - desc.first_label;
            catchBlocks.push_back(desc);
        }
    } else if (numSwitches != 0 || m_CatchBlocks.NumObjects() != 0) {
        return false;
    }

    // Serialize sorted compact m_ProgToSource
    std::vector<ScbProgSourceEntry> progToSource;
    if (m_ProgLength > 0 && m_ProgToSource != NULL) {
        progToSource.reserve(m_ProgToSource->size());
        con_set_enum<const uchar *, sourceinfo_t>         en(*m_ProgToSource);
        con_set_enum<const uchar *, sourceinfo_t>::Entry *entry;
        for (entry = en.NextElement(); entry != NULL; entry = en.NextElement()) {
            const unsigned char *ptr = entry->GetKey();
            if (ptr >= m_ProgBuffer && ptr < m_ProgBuffer + m_ProgLength) {
                ScbProgSourceEntry ps;
                ps.code_offset = static_cast<uint32_t>(ptr - m_ProgBuffer);
                ps.source_pos  = entry->value.sourcePos;
                ps.column      = entry->value.column;
                ps.line        = entry->value.line;
                progToSource.push_back(ps);
            }
        }
        std::sort(
            progToSource.begin(),
            progToSource.end(),
            [](const ScbProgSourceEntry& a, const ScbProgSourceEntry& b) { return a.code_offset < b.code_offset; }
        );
        progToSource.erase(
            std::unique(
                progToSource.begin(),
                progToSource.end(),
                [](const ScbProgSourceEntry& a, const ScbProgSourceEntry& b) { return a.code_offset == b.code_offset; }
            ),
            progToSource.end()
        );
    } else if (m_ProgLength > 0 && !m_CompactProgToSource.empty()) {
        progToSource.reserve(m_CompactProgToSource.size());
        for (const prog_source_entry_t& e : m_CompactProgToSource) {
            if (e.codeOffset < m_ProgLength) {
                ScbProgSourceEntry ps;
                ps.code_offset = e.codeOffset;
                ps.source_pos  = e.sourcePos;
                ps.column      = e.column;
                ps.line        = e.line;
                progToSource.push_back(ps);
            }
        }
    }

    // Lay out flat binary sections (all typed arrays 4-byte aligned)
    const std::vector<ScbStringEntry>& strEntries = strTable.Entries();
    const std::vector<char>&           strBlob    = strTable.Blob();

    size_t cur = sizeof(ScbHeader);

    const size_t canonicalPathOff = ScbAlignUp4(cur);
    cur                           = canonicalPathOff + normPath.size() + 1u;

    const size_t strTableOff = ScbAlignUp4(cur);
    cur                      = strTableOff + strEntries.size() * sizeof(ScbStringEntry);

    const size_t strRelocOff = ScbAlignUp4(cur);
    cur                      = strRelocOff + strRelocs.size() * sizeof(ScbRelocEntry);

    const size_t switchRelocOff = ScbAlignUp4(cur);
    cur                         = switchRelocOff + switchRelocs.size() * sizeof(ScbRelocEntry);

    const size_t mainLabelsOff = ScbAlignUp4(cur);
    cur                        = mainLabelsOff + mainLabels.size() * sizeof(ScbLabelEntry);

    const size_t switchTablesOff = ScbAlignUp4(cur);
    cur                          = switchTablesOff + switchTables.size() * sizeof(ScbStateTableDesc);

    const size_t catchBlocksOff = ScbAlignUp4(cur);
    cur                         = catchBlocksOff + catchBlocks.size() * sizeof(ScbCatchBlockDesc);

    const size_t auxLabelsOff = ScbAlignUp4(cur);
    cur                       = auxLabelsOff + auxLabels.size() * sizeof(ScbLabelEntry);

    const size_t progToSourceOff = ScbAlignUp4(cur);
    cur                          = progToSourceOff + progToSource.size() * sizeof(ScbProgSourceEntry);

    const size_t progOff = ScbAlignUp4(cur);
    cur                  = progOff + strippedProg.size();

    const size_t strBlobOff = ScbAlignUp4(cur);
    cur                     = strBlobOff + strBlob.size();

    if (cur > kScbMaxFileBytes) {
        return false;
    }

    std::vector<uint8_t> outBytes(cur, 0u);

    std::memcpy(outBytes.data() + canonicalPathOff, normPath.data(), normPath.size());
    outBytes[canonicalPathOff + normPath.size()] = '\0';

    if (!strEntries.empty()) {
        std::memcpy(outBytes.data() + strTableOff, strEntries.data(), strEntries.size() * sizeof(ScbStringEntry));
    }
    if (!strRelocs.empty()) {
        std::memcpy(outBytes.data() + strRelocOff, strRelocs.data(), strRelocs.size() * sizeof(ScbRelocEntry));
    }
    if (!switchRelocs.empty()) {
        std::memcpy(
            outBytes.data() + switchRelocOff, switchRelocs.data(), switchRelocs.size() * sizeof(ScbRelocEntry)
        );
    }
    if (!mainLabels.empty()) {
        std::memcpy(outBytes.data() + mainLabelsOff, mainLabels.data(), mainLabels.size() * sizeof(ScbLabelEntry));
    }
    if (!switchTables.empty()) {
        std::memcpy(
            outBytes.data() + switchTablesOff, switchTables.data(), switchTables.size() * sizeof(ScbStateTableDesc)
        );
    }
    if (!catchBlocks.empty()) {
        std::memcpy(
            outBytes.data() + catchBlocksOff, catchBlocks.data(), catchBlocks.size() * sizeof(ScbCatchBlockDesc)
        );
    }
    if (!auxLabels.empty()) {
        std::memcpy(outBytes.data() + auxLabelsOff, auxLabels.data(), auxLabels.size() * sizeof(ScbLabelEntry));
    }
    if (!progToSource.empty()) {
        std::memcpy(
            outBytes.data() + progToSourceOff, progToSource.data(), progToSource.size() * sizeof(ScbProgSourceEntry)
        );
    }
    if (!strippedProg.empty()) {
        std::memcpy(outBytes.data() + progOff, strippedProg.data(), strippedProg.size());
    }
    if (!strBlob.empty()) {
        std::memcpy(outBytes.data() + strBlobOff, strBlob.data(), strBlob.size());
    }

    const auto    *srcBytes     = static_cast<const uint8_t *>(sourceBuffer);
    const uint64_t contentFnv1a = ScbFnv1a64(srcBytes, sourceLength);
    const uint32_t contentCrc32 = ScbComputeCrc32(srcBytes, sourceLength);

    ScbHeader hdr{};
    std::memcpy(hdr.magic, kScbMagic, sizeof(kScbMagic));
    hdr.version               = kScbFormatVersion;
    hdr.endian_marker         = kScbEndianMarker;
    hdr.ptr_size              = static_cast<uint8_t>(sizeof(void *));
    hdr.ev_size               = static_cast<uint8_t>(sizeof(op_ev_t));
    hdr.const_str_size        = static_cast<uint8_t>(sizeof(const_str));
    hdr.key_mode              = static_cast<uint8_t>(keyMode);
    hdr.flags                 = 0u;
    hdr.event_def_schema_hash = schemaHash;
    hdr.canonical_path_hash   = pathHash;
    hdr.pak_manifest_hash_lo  = pakHash.lo;
    hdr.pak_manifest_hash_hi  = pakHash.hi;
    hdr.loose_stamp_hash      = looseStampHash;
    hdr.content_fnv1a64       = contentFnv1a;
    hdr.loose_file_count      = looseCount;
    hdr.source_length         = static_cast<uint32_t>(sourceLength);
    hdr.content_crc32         = contentCrc32;
    hdr.total_size            = static_cast<uint32_t>(outBytes.size());
    hdr.payload_crc32         = ScbComputeCrc32(outBytes.data() + sizeof(ScbHeader), outBytes.size() - sizeof(ScbHeader));
    hdr.required_stack_size   = static_cast<uint32_t>(requiredStackSize);
    hdr.canonical_path_offset = static_cast<uint32_t>(canonicalPathOff);
    hdr.canonical_path_length = static_cast<uint32_t>(normPath.size());
    hdr.prog_offset           = static_cast<uint32_t>(progOff);
    hdr.prog_length           = static_cast<uint32_t>(strippedProg.size());
    hdr.string_table_count    = static_cast<uint32_t>(strEntries.size());
    hdr.string_table_offset   = static_cast<uint32_t>(strTableOff);
    hdr.string_blob_offset    = static_cast<uint32_t>(strBlobOff);
    hdr.string_blob_size      = static_cast<uint32_t>(strBlob.size());
    hdr.str_reloc_count       = static_cast<uint32_t>(strRelocs.size());
    hdr.str_reloc_offset      = static_cast<uint32_t>(strRelocOff);
    hdr.switch_reloc_count    = static_cast<uint32_t>(switchRelocs.size());
    hdr.switch_reloc_offset   = static_cast<uint32_t>(switchRelocOff);
    hdr.main_label_count      = static_cast<uint32_t>(mainLabels.size());
    hdr.main_labels_offset    = static_cast<uint32_t>(mainLabelsOff);
    hdr.switch_table_count    = static_cast<uint32_t>(switchTables.size());
    hdr.switch_tables_offset  = static_cast<uint32_t>(switchTablesOff);
    hdr.catch_block_count     = static_cast<uint32_t>(catchBlocks.size());
    hdr.catch_blocks_offset   = static_cast<uint32_t>(catchBlocksOff);
    hdr.aux_label_count       = static_cast<uint32_t>(auxLabels.size());
    hdr.aux_labels_offset     = static_cast<uint32_t>(auxLabelsOff);
    hdr.prog_to_source_count  = static_cast<uint32_t>(progToSource.size());
    hdr.prog_to_source_offset = static_cast<uint32_t>(progToSourceOff);

    std::memcpy(outBytes.data(), &hdr, sizeof(hdr));

    return ScbWriteFileAtomic(cacheDir, cachePath, outBytes.data(), outBytes.size());
}
