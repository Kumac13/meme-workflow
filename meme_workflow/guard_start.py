"""parent_guard.py の写しを、コンパイル済みのもの(Python のキャッシュ)から動かす入口。引数は、写しの場所と、写しに渡す引数。

直接動かすと、道具を使うたびに全文をコンパイルするので遅い。コンパイル済みのものは Python が作り、写しか Python の版が
変われば作り直す。読めなければ、ソースから動かす。ソースも動かなければ異常終了し、hook の onFailure が操作を止める。
"""
import os
import sys


def load(source):
    folder, name = os.path.split(source)
    sys.dont_write_bytecode = False             # macOS 付属の Python は、-I を付けると書かない
    sys.path.append(folder)                     # 末尾なので、標準ライブラリより先に読まれるものは無い
    try:
        return __import__(name[:-len(".py")]).main
    except Exception:
        with open(source, "rb") as f:
            scope = {"__name__": "parent_guard", "__file__": source}
            exec(compile(f.read(), source, "exec"), scope)
        return scope["main"]
    finally:
        sys.path.remove(folder)


if __name__ == "__main__":
    sys.exit(load(sys.argv[1])(sys.argv[2:]))
