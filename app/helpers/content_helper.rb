# encoding: utf-8
require 'fiddle'
require 'rbconfig'

module ContentHelper

  def spellcheck(html)
    html = h html unless html.html_safe?
    HTML_Spellchecker.french.spellcheck(html).html_safe
  end

  def htmldiff(was, new)
    native = NativeDiff.call(was, new)
    return native.html_safe if native

    dmp = DiffPatchMatch.new
    diffs = dmp.diff_main(was || "", new)
    dmp.diff_cleanupSemantic diffs
    diffs.map do |diff|
      case diff.op
      when :equal   then h diff.text
      when :delete  then %Q{<del class="diff">#{h diff.text}</del>}
      when :insert  then %Q{<ins class="diff">#{h diff.text}</ins>}
      end
    end.join.html_safe
  end

  # Optional in-process Rust library built from lib/linuxfr_diff; falls back to
  # DiffPatchMatch when the shared object has not been compiled.
  module NativeDiff
    module_function

    def load
      return @loaded if defined?(@loaded)
      ext = RbConfig::CONFIG['host_os'] =~ /darwin/i ? 'dylib' : 'so'
      path = File.expand_path("../../lib/linuxfr_diff/target/release/liblinuxfr_diff.#{ext}", __dir__)
      if File.file?(path)
        handle = Fiddle.dlopen(path)
        @diff_fn = Fiddle::Function.new(
          handle['linuxfr_html_diff'],
          [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T, Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T, Fiddle::TYPE_VOIDP],
          Fiddle::TYPE_VOIDP
        )
        @free_fn = Fiddle::Function.new(
          handle['linuxfr_diff_free'],
          [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T],
          Fiddle::TYPE_VOID
        )
        @loaded = true
      else
        @loaded = false
      end
    rescue StandardError
      @loaded = false
    end

    def call(was, new)
      return nil unless load
      was_s = (was || "").encode(Encoding::UTF_8)
      new_s = (new || "").encode(Encoding::UTF_8)
      len_buf = [0].pack('Q')
      ptr = @diff_fn.call(was_s, was_s.bytesize, new_s, new_s.bytesize, len_buf)
      return nil if ptr.null?
      out_len = len_buf.unpack1('Q')
      ptr.to_s(out_len).force_encoding(Encoding::UTF_8)
    ensure
      @free_fn.call(ptr, out_len) if defined?(ptr) && ptr && !ptr.null? && defined?(out_len) && out_len
    end
  end

end
